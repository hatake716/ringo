//! macOS-style window chrome, profile card, appearance preview thumbnails,
//! and dynamic Liquid Glass / Matugen surface provider for System Settings.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::f64::consts::PI;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use adw::prelude::*;
use glib::clone;

use crate::helpers;

/// Sidebar panel IDs that begin a new visual group (preceded by a hairline separator).
pub const SIDEBAR_GROUP_STARTS: &[&str] = &[
    "notifications",
    "system",
    "lock-screen",
    "keyboard",
];

const WM_PREFS_SCHEMA: &str = "org.gnome.desktop.wm.preferences";
const BUTTON_LAYOUT_KEY: &str = "button-layout";

/// Parse the left side of `button-layout` (e.g. `"close,minimize,maximize:"`).
pub fn parse_left_buttons(layout: &str) -> Vec<&'static str> {
    let left = layout.split(':').next().unwrap_or("");
    let mut out = Vec::new();
    for token in left.split(',') {
        match token.trim() {
            "close" => out.push("close"),
            "minimize" => out.push("minimize"),
            "maximize" => out.push("maximize"),
            _ => {}
        }
    }
    if out.is_empty() {
        vec!["close", "minimize", "maximize"]
    } else {
        out
    }
}

fn read_left_buttons() -> Vec<&'static str> {
    let Some(settings) = crate::helpers::try_settings(WM_PREFS_SCHEMA) else {
        return vec!["close", "minimize", "maximize"];
    };
    let has_key = settings
        .settings_schema()
        .is_some_and(|s| s.has_key(BUTTON_LAYOUT_KEY));
    if !has_key {
        return vec!["close", "minimize", "maximize"];
    }
    parse_left_buttons(settings.string(BUTTON_LAYOUT_KEY).as_str())
}

/// Build macOS traffic-light window controls with crisp Cairo hover glyphs.
pub fn build_traffic_lights(window: &adw::ApplicationWindow) -> gtk::Box {
    let order = read_left_buttons();
    let container = app_common::make_box(false, 8, "settings-traffic-lights");
    container.set_valign(gtk::Align::Center);

    let hovered = Rc::new(Cell::new(false));
    let areas: Rc<RefCell<Vec<gtk::DrawingArea>>> = Rc::new(RefCell::new(Vec::new()));

    for action in order {
        let tooltip = match action {
            "close" => "閉じる",
            "minimize" => "最小化",
            _ => "拡大 / 元に戻す",
        };
        let btn = gtk::Button::new();
        btn.add_css_class("settings-traffic-light");
        btn.add_css_class(action);
        btn.set_size_request(13, 13);
        btn.set_valign(gtk::Align::Center);
        btn.set_halign(gtk::Align::Center);
        btn.set_can_focus(false);
        btn.set_tooltip_text(Some(tooltip));
        btn.update_property(&[gtk::accessible::Property::Label(tooltip)]);

        let glyph = gtk::DrawingArea::new();
        glyph.set_content_width(13);
        glyph.set_content_height(13);
        glyph.set_halign(gtk::Align::Fill);
        glyph.set_valign(gtk::Align::Fill);

        let hov_draw = Rc::clone(&hovered);
        let win_weak = window.downgrade();
        glyph.set_draw_func(move |_da, cr, w, h| {
            let is_active = win_weak
                .upgrade()
                .map(|win| win.is_active())
                .unwrap_or(true);
            if !hov_draw.get() && !is_active {
                return;
            }
            if !hov_draw.get() {
                return;
            }
            let cx = f64::from(w) / 2.0;
            let cy = f64::from(h) / 2.0;
            cr.set_line_width(1.2);
            cr.set_line_cap(cairo::LineCap::Round);
            match action {
                "close" => {
                    cr.set_source_rgba(77.0 / 255.0, 0.0, 0.0, 0.82);
                    let r = 2.6;
                    cr.move_to(cx - r, cy - r);
                    cr.line_to(cx + r, cy + r);
                    cr.move_to(cx - r, cy + r);
                    cr.line_to(cx + r, cy - r);
                    let _ = cr.stroke();
                }
                "minimize" => {
                    cr.set_source_rgba(145.0 / 255.0, 82.0 / 255.0, 0.0, 0.82);
                    let r = 3.1;
                    cr.move_to(cx - r, cy);
                    cr.line_to(cx + r, cy);
                    let _ = cr.stroke();
                }
                _ => {
                    cr.set_source_rgba(0.0, 96.0 / 255.0, 0.0, 0.82);
                    let r = 2.85;
                    cr.move_to(cx - r, cy);
                    cr.line_to(cx + r, cy);
                    cr.move_to(cx, cy - r);
                    cr.line_to(cx, cy + r);
                    let _ = cr.stroke();
                }
            }
        });

        btn.set_child(Some(&glyph));
        areas.borrow_mut().push(glyph);

        let win_click = window.clone();
        btn.connect_clicked(move |_| match action {
            "close" => win_click.close(),
            "minimize" => win_click.minimize(),
            _ => {
                if win_click.is_maximized() {
                    win_click.unmaximize();
                } else {
                    win_click.maximize();
                }
            }
        });

        container.append(&btn);
    }

    let motion = gtk::EventControllerMotion::new();
    let hov_enter = Rc::clone(&hovered);
    let areas_enter = Rc::clone(&areas);
    motion.connect_enter(move |_, _, _| {
        hov_enter.set(true);
        for a in areas_enter.borrow().iter() {
            a.queue_draw();
        }
    });
    let hov_leave = Rc::clone(&hovered);
    let areas_leave = Rc::clone(&areas);
    motion.connect_leave(move |_| {
        hov_leave.set(false);
        for a in areas_leave.borrow().iter() {
            a.queue_draw();
        }
    });
    container.add_controller(motion);

    let areas_active = Rc::clone(&areas);
    window.connect_is_active_notify(move |_| {
        for a in areas_active.borrow().iter() {
            a.queue_draw();
        }
    });

    container
}

/// Build a Finder-style connected back/forward navigation capsule.
pub fn build_nav_capsule(back_btn: &gtk::Button, forward_btn: &gtk::Button) -> gtk::Box {
    back_btn.add_css_class("settings-nav-btn");
    back_btn.add_css_class("settings-nav-left");
    back_btn.set_valign(gtk::Align::Center);

    forward_btn.add_css_class("settings-nav-btn");
    forward_btn.add_css_class("settings-nav-right");
    forward_btn.set_valign(gtk::Align::Center);

    let sep = gtk::Box::new(gtk::Orientation::Vertical, 0);
    sep.add_css_class("settings-nav-sep");

    let capsule = app_common::make_box(false, 0, "settings-nav-capsule");
    capsule.set_valign(gtk::Align::Center);
    capsule.append(back_btn);
    capsule.append(&sep);
    capsule.append(forward_btn);
    capsule
}

const ACCOUNTS_BUS_NAME: &str = "org.freedesktop.Accounts";
const ACCOUNTS_USER_IFACE: &str = "org.freedesktop.Accounts.User";
const AVATAR_DISPLAY_SIZE: i32 = 72;
const AVATAR_EXPORT_SIZES: &[i32] = &[512, 384, 256, 192, 128];
const ACCOUNTS_MAX_ICON_BYTES: usize = 950_000;
const MAX_COVER_LOAD_DIM: i32 = 4096;

static TEMP_AVATAR_SEQ: AtomicU64 = AtomicU64::new(0);

fn accounts_user_path() -> String {
    let uid = unsafe { libc::getuid() };
    format!("/org/freedesktop/Accounts/User{uid}")
}

fn accounts_icon_path() -> PathBuf {
    let user = glib::user_name().to_string_lossy().into_owned();
    PathBuf::from(format!("/var/lib/AccountsService/icons/{user}"))
}

fn user_face_path() -> PathBuf {
    glib::home_dir().join(".face")
}

fn read_accounts_icon_file() -> Option<PathBuf> {
    let bus = gio::bus_get_sync(gio::BusType::System, gio::Cancellable::NONE).ok()?;
    let res = bus
        .call_sync(
            Some(ACCOUNTS_BUS_NAME),
            &accounts_user_path(),
            "org.freedesktop.DBus.Properties",
            "Get",
            Some(&(ACCOUNTS_USER_IFACE, "IconFile").to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            1500,
            gio::Cancellable::NONE,
        )
        .ok()?;
    let (val,) = res.get::<(glib::Variant,)>()?;
    let path = val.get::<String>()?;
    let trimmed = path.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(PathBuf::from(trimmed))
    }
}

fn avatar_candidate_paths() -> Vec<PathBuf> {
    let mut paths = Vec::with_capacity(3);
    if let Some(icon_file) = read_accounts_icon_file() {
        paths.push(icon_file);
    }
    let accounts_icon = accounts_icon_path();
    if !paths.contains(&accounts_icon) {
        paths.push(accounts_icon);
    }
    let face = user_face_path();
    if !paths.contains(&face) {
        paths.push(face);
    }
    paths
}

fn compute_cover_dimensions(
    src_w: i32,
    src_h: i32,
    target: i32,
    scalable: bool,
) -> Option<(i32, i32)> {
    if src_w <= 0 || src_h <= 0 || target <= 0 {
        return None;
    }
    let w64 = i64::from(src_w);
    let h64 = i64::from(src_h);
    let min_side = w64.min(h64);
    let t64 = i64::from(target);

    let (mut sw, mut sh) = if scalable || min_side > t64 {
        let sw = t64.max((w64 * t64 + min_side - 1) / min_side);
        let sh = t64.max((h64 * t64 + min_side - 1) / min_side);
        (sw, sh)
    } else {
        (w64, h64)
    };

    let max_dim = i64::from(MAX_COVER_LOAD_DIM);
    let current_max = sw.max(sh);
    if current_max > max_dim {
        sw = ((sw * max_dim + current_max - 1) / current_max).max(1);
        sh = ((sh * max_dim + current_max - 1) / current_max).max(1);
    }
    Some((i32::try_from(sw).ok()?, i32::try_from(sh).ok()?))
}

fn decode_square_pixbuf(path: &Path, target_size: i32) -> Result<gdk_pixbuf::Pixbuf, String> {
    if !path.is_file() {
        return Err("選択した画像ファイルが見つかりませんでした".to_string());
    }
    let Some((fmt, src_w, src_h)) = gdk_pixbuf::Pixbuf::file_info(path) else {
        return Err("対応している画像形式ではありません".to_string());
    };
    let Some((scaled_w, scaled_h)) =
        compute_cover_dimensions(src_w, src_h, target_size, fmt.is_scalable())
    else {
        return Err("画像のサイズを読み取れませんでした".to_string());
    };
    let pb = gdk_pixbuf::Pixbuf::from_file_at_scale(path, scaled_w, scaled_h, true)
        .map_err(|err| format!("画像を読み込めませんでした: {}", err.message()))?;
    let pb = pb.apply_embedded_orientation().unwrap_or(pb);
    let w = pb.width();
    let h = pb.height();
    let side = w.min(h);
    if side <= 0 {
        return Err("画像のサイズが無効です".to_string());
    }
    let x = (w - side) / 2;
    let y = (h - side) / 2;
    let cropped = pb
        .new_subpixbuf(x, y, side, side)
        .copy()
        .ok_or_else(|| "画像の切り抜きに失敗しました".to_string())?;
    if cropped.width() > target_size {
        cropped
            .scale_simple(target_size, target_size, gdk_pixbuf::InterpType::Bilinear)
            .ok_or_else(|| "画像の縮小に失敗しました".to_string())
    } else {
        Ok(cropped)
    }
}

fn prepare_avatar_png_bytes(path: &Path) -> Result<Vec<u8>, String> {
    let base = decode_square_pixbuf(path, AVATAR_EXPORT_SIZES[0])?;
    let mut best = base
        .save_to_bufferv("png", &[("compression", "9")])
        .map_err(|err| format!("PNG への変換に失敗しました: {}", err.message()))?;
    if best.len() <= ACCOUNTS_MAX_ICON_BYTES {
        return Ok(best);
    }
    for &size in &AVATAR_EXPORT_SIZES[1..] {
        if size >= base.width() {
            continue;
        }
        let Some(scaled) = base.scale_simple(size, size, gdk_pixbuf::InterpType::Bilinear) else {
            continue;
        };
        let encoded = scaled
            .save_to_bufferv("png", &[("compression", "9")])
            .map_err(|err| format!("PNG への変換に失敗しました: {}", err.message()))?;
        if encoded.len() <= ACCOUNTS_MAX_ICON_BYTES {
            return Ok(encoded);
        }
        best = encoded;
    }
    if best.len() <= ACCOUNTS_MAX_ICON_BYTES {
        Ok(best)
    } else {
        Err("画像データが大きすぎるため設定できませんでした".to_string())
    }
}

struct TempFileGuard(Option<PathBuf>);

impl TempFileGuard {
    fn path(&self) -> &Path {
        self.0.as_deref().unwrap_or_else(|| Path::new(""))
    }

    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn write_unique_temp_file(dir: &Path, prefix: &str, bytes: &[u8]) -> Result<TempFileGuard, String> {
    std::fs::create_dir_all(dir)
        .map_err(|err| format!("一時ディレクトリを作成できませんでした: {err}"))?;
    let pid = std::process::id();
    for _ in 0..32 {
        let seq = TEMP_AVATAR_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("{prefix}-{pid}-{seq}.png"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(mut file) => {
                let guard = TempFileGuard(Some(path));
                file.write_all(bytes)
                    .map_err(|err| format!("一時ファイルを書き込めませんでした: {err}"))?;
                file.flush()
                    .map_err(|err| format!("一時ファイルの保存に失敗しました: {err}"))?;
                return Ok(guard);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(format!("一時ファイルを作成できませんでした: {err}")),
        }
    }
    Err("一時ファイルの作成に失敗しました".to_string())
}

fn write_face_file(face_path: &Path, png_bytes: &[u8]) -> Result<(), String> {
    let Some(parent) = face_path.parent() else {
        return Err("ホームディレクトリを特定できませんでした".to_string());
    };
    let mut tmp = write_unique_temp_file(parent, ".face-ringo-tmp", png_bytes)?;
    std::fs::rename(tmp.path(), face_path)
        .map_err(|err| format!("{} を保存できませんでした: {err}", face_path.display()))?;
    tmp.disarm();
    Ok(())
}

fn set_accounts_icon_file(icon_path: &str) -> Result<(), String> {
    let bus = gio::bus_get_sync(gio::BusType::System, gio::Cancellable::NONE)
        .map_err(|err| format!("システムバスに接続できませんでした: {}", err.message()))?;
    bus.call_sync(
        Some(ACCOUNTS_BUS_NAME),
        &accounts_user_path(),
        ACCOUNTS_USER_IFACE,
        "SetIconFile",
        Some(&(icon_path,).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        10_000,
        gio::Cancellable::NONE,
    )
    .map(|_| ())
    .map_err(|err| {
        let msg = err.message();
        if msg.contains("PermissionDenied")
            || msg.contains("AuthorizationRequired")
            || msg.to_lowercase().contains("not authorized")
        {
            "プロフィール画像を変更する権限がありません".to_string()
        } else {
            helpers::dbus_short_error(&err)
        }
    })
}

fn apply_user_avatar_png(png_bytes: &[u8]) -> Result<(), String> {
    let cache_dir = glib::user_cache_dir().join("ringo-system-settings");
    let temp = write_unique_temp_file(&cache_dir, "avatar-upload", png_bytes)?;
    let temp_str = temp
        .path()
        .to_str()
        .ok_or_else(|| "一時ファイルのパスを変換できませんでした".to_string())?;

    let face_path = user_face_path();
    match set_accounts_icon_file(temp_str) {
        Ok(()) => {
            if face_path.symlink_metadata().is_ok() {
                let _ = write_face_file(&face_path, png_bytes);
            }
            Ok(())
        }
        Err(accounts_err) => {
            if !accounts_icon_path().exists() && write_face_file(&face_path, png_bytes).is_ok() {
                Ok(())
            } else {
                Err(accounts_err)
            }
        }
    }
}

fn reset_user_avatar() -> Result<(), String> {
    let accounts_res = set_accounts_icon_file("");
    let face_path = user_face_path();
    if let Err(err) = std::fs::remove_file(&face_path) {
        if err.kind() != std::io::ErrorKind::NotFound {
            return Err(format!("{} を削除できませんでした: {err}", face_path.display()));
        }
    }
    match accounts_res {
        Ok(()) => Ok(()),
        Err(err) => {
            if accounts_icon_path().exists() {
                Err(err)
            } else {
                Ok(())
            }
        }
    }
}

fn load_avatar_pixbuf_from_paths(candidates: &[PathBuf]) -> Option<gdk_pixbuf::Pixbuf> {
    for path in candidates {
        if !path.is_file() {
            continue;
        }
        if let Ok(pb) = decode_square_pixbuf(path, AVATAR_DISPLAY_SIZE) {
            return Some(pb);
        }
    }
    None
}

fn load_avatar_pixbuf() -> Option<gdk_pixbuf::Pixbuf> {
    let candidates = avatar_candidate_paths();
    load_avatar_pixbuf_from_paths(&candidates)
}

fn draw_pixbuf_circle(cr: &cairo::Context, pb: &gdk_pixbuf::Pixbuf, size: f64) {
    let w = pb.width() as f64;
    let h = pb.height() as f64;
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let scale = (size / w).max(size / h);
    let draw_w = w * scale;
    let draw_h = h * scale;
    let ox = (size - draw_w) / 2.0;
    let oy = (size - draw_h) / 2.0;

    let _ = cr.save();
    cr.new_sub_path();
    cr.arc(size / 2.0, size / 2.0, size / 2.0 - 0.5, 0.0, 2.0 * PI);
    cr.clip();

    cr.translate(ox, oy);
    cr.scale(scale, scale);

    let has_alpha = pb.has_alpha();
    let rowstride = pb.rowstride() as usize;
    let pixels = pb.read_pixel_bytes();
    let src = pixels.as_ref();
    let iw = pb.width() as usize;
    let ih = pb.height() as usize;
    let n_chan = if has_alpha { 4 } else { 3 };
    let mut argb = vec![0u8; iw * ih * 4];
    for row in 0..ih {
        for col in 0..iw {
            let si = row * rowstride + col * n_chan;
            if si + n_chan > src.len() {
                continue;
            }
            let (r, g, b, a) = if has_alpha {
                (src[si], src[si + 1], src[si + 2], src[si + 3])
            } else {
                (src[si], src[si + 1], src[si + 2], 255)
            };
            let di = (row * iw + col) * 4;
            let af = f32::from(a) / 255.0;
            let pr = (f32::from(r) * af).round() as u8;
            let pg = (f32::from(g) * af).round() as u8;
            let pb_c = (f32::from(b) * af).round() as u8;
            // Cairo ARgb32 is native-endian u32 (BGRA on little-endian x86_64).
            let px = (u32::from(a) << 24)
                | (u32::from(pr) << 16)
                | (u32::from(pg) << 8)
                | u32::from(pb_c);
            argb[di..di + 4].copy_from_slice(&px.to_ne_bytes());
        }
    }
    if let Ok(surf) = cairo::ImageSurface::create_for_data(
        argb,
        cairo::Format::ARgb32,
        iw as i32,
        ih as i32,
        (iw * 4) as i32,
    ) {
        let _ = cr.set_source_surface(&surf, 0.0, 0.0);
        cr.source().set_filter(cairo::Filter::Bilinear);
        let _ = cr.paint();
    }
    let _ = cr.restore();
}

fn parse_os_subtitle_label(content: &str) -> String {
    let mut name: Option<String> = None;
    let mut version_id: Option<String> = None;
    for raw in content.lines() {
        let line = raw.trim();
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let val = v.trim().trim_matches('"').trim_matches('\'').trim();
        if val.is_empty() {
            continue;
        }
        match k.trim() {
            "NAME" => name = Some(val.to_string()),
            "VERSION_ID" => version_id = Some(val.to_string()),
            _ => {}
        }
    }
    let os_name = name.unwrap_or_else(|| "Ringo".to_string());
    match version_id {
        Some(ver) => format!("{os_name} {ver}"),
        None => os_name,
    }
}

fn read_os_subtitle_label() -> String {
    std::fs::read_to_string("/etc/os-release")
        .or_else(|_| std::fs::read_to_string("/usr/lib/os-release"))
        .map(|s| parse_os_subtitle_label(&s))
        .unwrap_or_else(|_| "Ringo".to_string())
}

fn build_context_menu_button(icon_name: &str, label_text: &str, destructive: bool) -> gtk::Button {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.set_halign(gtk::Align::Fill);
    row.set_hexpand(true);
    let icon = gtk::Image::from_icon_name(icon_name);
    icon.set_pixel_size(15);
    let lbl = gtk::Label::new(Some(label_text));
    lbl.set_xalign(0.0);
    lbl.set_hexpand(true);
    row.append(&icon);
    row.append(&lbl);

    let btn = gtk::Button::new();
    btn.set_halign(gtk::Align::Fill);
    btn.set_hexpand(true);
    btn.add_css_class("flat");
    if destructive {
        btn.add_css_class("profile-avatar-reset-btn");
    }
    btn.set_child(Some(&row));
    btn
}

fn choose_avatar_image(
    anchor: &gtk::Button,
    busy: &Rc<Cell<bool>>,
    reload_avatar: &Rc<dyn Fn()>,
) {
    if busy.get() {
        return;
    }
    let dialog = gtk::FileDialog::builder()
        .title("プロフィール画像を選択")
        .modal(true)
        .build();
    let image_filter = gtk::FileFilter::new();
    image_filter.set_name(Some("画像ファイル"));
    image_filter.add_mime_type("image/*");
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&image_filter);
    dialog.set_filters(Some(&filters));
    dialog.set_default_filter(Some(&image_filter));
    if let Some(pictures) = glib::user_special_dir(glib::UserDirectory::Pictures) {
        if pictures.is_dir() {
            dialog.set_initial_folder(Some(&gio::File::for_path(pictures)));
        }
    }

    let root_win = anchor.root().and_downcast::<gtk::Window>();
    let btn_weak = anchor.downgrade();
    let busy_cb = Rc::clone(busy);
    let reload_cb = Rc::clone(reload_avatar);
    dialog.open(root_win.as_ref(), gio::Cancellable::NONE, move |res| {
        let file = match res {
            Ok(f) => f,
            Err(err) => {
                if !err.matches(gtk::DialogError::Dismissed) {
                    if let Some(btn) = btn_weak.upgrade() {
                        helpers::show_error_for(&btn, "画像を開けませんでした", err.message());
                    }
                }
                return;
            }
        };
        let Some(source_path) = file.path() else {
            if let Some(btn) = btn_weak.upgrade() {
                helpers::show_error_for(
                    &btn,
                    "この画像は設定できません",
                    "ローカルの画像ファイルを選んでください",
                );
            }
            return;
        };
        if busy_cb.get() {
            return;
        }
        busy_cb.set(true);
        let busy_done = Rc::clone(&busy_cb);
        let reload_done = Rc::clone(&reload_cb);
        let btn_done = btn_weak.clone();
        glib::MainContext::default().spawn_local(async move {
            let result = gio::spawn_blocking(move || {
                let png = prepare_avatar_png_bytes(&source_path)?;
                apply_user_avatar_png(&png)
            })
            .await
            .unwrap_or_else(|_| Err("バックグラウンド処理に失敗しました".to_string()));
            busy_done.set(false);
            match result {
                Ok(()) => reload_done(),
                Err(msg) => {
                    if let Some(btn) = btn_done.upgrade() {
                        helpers::show_error_for(
                            &btn,
                            "プロフィール画像を差し替えられませんでした",
                            &msg,
                        );
                    }
                }
            }
        });
    });
}

fn confirm_reset_avatar(
    anchor: &gtk::Button,
    busy: &Rc<Cell<bool>>,
    reload_avatar: &Rc<dyn Fn()>,
) {
    if busy.get() {
        return;
    }
    let Some(window) = anchor.root().and_downcast::<adw::ApplicationWindow>() else {
        return;
    };
    let dialog = adw::AlertDialog::new(
        Some("プロフィール画像を初期アイコンに戻しますか？"),
        Some("現在設定されているプロフィール画像を解除し、イニシャル表示に戻します。"),
    );
    dialog.add_response("cancel", "キャンセル");
    dialog.add_response("reset", "戻す");
    dialog.set_response_appearance("reset", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");

    let btn_weak = anchor.downgrade();
    let busy_cb = Rc::clone(busy);
    let reload_cb = Rc::clone(reload_avatar);
    dialog.connect_response(None, move |_, response| {
        if response != "reset" || busy_cb.get() {
            return;
        }
        busy_cb.set(true);
        let busy_done = Rc::clone(&busy_cb);
        let reload_done = Rc::clone(&reload_cb);
        let btn_done = btn_weak.clone();
        glib::MainContext::default().spawn_local(async move {
            let result = gio::spawn_blocking(reset_user_avatar)
                .await
                .unwrap_or_else(|_| Err("バックグラウンド処理に失敗しました".to_string()));
            busy_done.set(false);
            match result {
                Ok(()) => reload_done(),
                Err(msg) => {
                    if let Some(btn) = btn_done.upgrade() {
                        helpers::show_error_for(
                            &btn,
                            "プロフィール画像を元に戻せませんでした",
                            &msg,
                        );
                    }
                }
            }
        });
    });
    dialog.present(Some(&window));
}

#[allow(clippy::too_many_arguments)]
fn open_avatar_context_menu(
    anchor: &gtk::Button,
    active_popover: &Rc<RefCell<Option<gtk::Popover>>>,
    has_custom_avatar: bool,
    busy: &Rc<Cell<bool>>,
    reload_avatar: &Rc<dyn Fn()>,
    x: f64,
    y: f64,
) {
    if let Some(existing) = active_popover.borrow_mut().take() {
        existing.popdown();
        if existing.parent().is_some() {
            existing.unparent();
        }
    }

    let popover = gtk::Popover::new();
    popover.add_css_class("profile-avatar-popover");
    popover.set_parent(anchor);
    popover.set_has_arrow(false);
    popover.set_halign(gtk::Align::Start);
    popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
    popover.connect_closed(clone!(
        #[strong]
        active_popover,
        move |p| {
            if active_popover.borrow().as_ref() == Some(p) {
                *active_popover.borrow_mut() = None;
            }
            let pw = p.downgrade();
            glib::idle_add_local_once(move || {
                if let Some(pop) = pw.upgrade() {
                    if pop.parent().is_some() {
                        pop.unparent();
                    }
                }
            });
        }
    ));

    let menu_box = app_common::make_box(true, 2, "profile-avatar-context-menu");
    let replace_btn = build_context_menu_button("insert-image-symbolic", "画像を差し替え…", false);
    replace_btn.set_sensitive(!busy.get());
    let pop_replace = popover.downgrade();
    let anchor_replace = anchor.clone();
    let busy_replace = Rc::clone(busy);
    let reload_replace = Rc::clone(reload_avatar);
    replace_btn.connect_clicked(move |_| {
        if let Some(p) = pop_replace.upgrade() {
            p.popdown();
        }
        choose_avatar_image(&anchor_replace, &busy_replace, &reload_replace);
    });
    menu_box.append(&replace_btn);

    if has_custom_avatar {
        let reset_btn =
            build_context_menu_button("edit-undo-symbolic", "初期アイコンに戻す", true);
        reset_btn.set_sensitive(!busy.get());
        let pop_reset = popover.downgrade();
        let anchor_reset = anchor.clone();
        let busy_reset = Rc::clone(busy);
        let reload_reset = Rc::clone(reload_avatar);
        reset_btn.connect_clicked(move |_| {
            if let Some(p) = pop_reset.upgrade() {
                p.popdown();
            }
            confirm_reset_avatar(&anchor_reset, &busy_reset, &reload_reset);
        });
        menu_box.append(&reset_btn);
    }

    popover.set_child(Some(&menu_box));
    *active_popover.borrow_mut() = Some(popover.clone());
    popover.popup();
}

/// Build a macOS Apple Account-style user profile card for the top of the sidebar.
pub fn build_profile_card<F: Fn() + 'static>(on_click: F) -> gtk::Button {
    let real = glib::real_name().to_string_lossy().into_owned();
    let user = glib::user_name().to_string_lossy().into_owned();
    let display_name = if !real.trim().is_empty() && real.trim() != "Unknown" {
        real
    } else if !user.trim().is_empty() {
        user
    } else {
        "ユーザー".to_string()
    };
    let host = glib::host_name().to_string();
    let os_label = read_os_subtitle_label();
    let subtitle = format!("{host} · {os_label}");
    let initial = display_name
        .chars()
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "U".to_string());

    let avatar_pb: Rc<RefCell<Option<gdk_pixbuf::Pixbuf>>> =
        Rc::new(RefCell::new(load_avatar_pixbuf()));
    let avatar = gtk::DrawingArea::new();
    avatar.set_content_width(36);
    avatar.set_content_height(36);
    avatar.set_valign(gtk::Align::Center);
    avatar.add_css_class("settings-profile-avatar");
    avatar.set_tooltip_text(Some("右クリックでプロフィール画像を差し替え"));

    let avatar_pb_draw = Rc::clone(&avatar_pb);
    avatar.set_draw_func(move |_da, cr, w, h| {
        let size = f64::from(w.min(h));
        let cx = f64::from(w) / 2.0;
        let cy = f64::from(h) / 2.0;
        let r = size / 2.0 - 0.5;

        if let Some(ref pb) = *avatar_pb_draw.borrow() {
            let _ = cr.save();
            cr.translate((f64::from(w) - size) / 2.0, (f64::from(h) - size) / 2.0);
            draw_pixbuf_circle(cr, pb, size);
            let _ = cr.restore();
        } else {
            let grad = cairo::LinearGradient::new(0.0, 0.0, size, size);
            grad.add_color_stop_rgb(0.0, 0.24, 0.53, 0.96);
            grad.add_color_stop_rgb(1.0, 0.45, 0.32, 0.89);
            cr.new_sub_path();
            cr.arc(cx, cy, r, 0.0, 2.0 * PI);
            let _ = cr.set_source(&grad);
            let _ = cr.fill();

            cr.select_font_face("sans", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
            cr.set_font_size(15.0);
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.96);
            if let Ok(ext) = cr.text_extents(&initial) {
                cr.move_to(
                    cx - ext.width() / 2.0 - ext.x_bearing(),
                    cy - ext.height() / 2.0 - ext.y_bearing(),
                );
                let _ = cr.show_text(&initial);
            }
        }

        // Subtle crisp circular ring
        cr.new_sub_path();
        cr.arc(cx, cy, r, 0.0, 2.0 * PI);
        let dark = adw::StyleManager::default().is_dark();
        if dark {
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.16);
        } else {
            cr.set_source_rgba(0.0, 0.0, 0.0, 0.10);
        }
        cr.set_line_width(1.0);
        let _ = cr.stroke();
    });

    let reload_avatar: Rc<dyn Fn()> = Rc::new(clone!(
        #[weak]
        avatar,
        #[strong]
        avatar_pb,
        move || {
            *avatar_pb.borrow_mut() = load_avatar_pixbuf();
            avatar.queue_draw();
        }
    ));

    let avatar_weak = avatar.downgrade();
    let dark_handler: Rc<RefCell<Option<glib::SignalHandlerId>>> = Rc::new(RefCell::new(None));
    let accounts_sub: Rc<RefCell<Option<(gio::DBusConnection, gio::SignalSubscriptionId)>>> =
        Rc::new(RefCell::new(None));
    avatar.connect_map(clone!(
        #[strong]
        dark_handler,
        #[strong]
        accounts_sub,
        #[strong]
        reload_avatar,
        move |_| {
            if let Some(old_id) = dark_handler.borrow_mut().take() {
                adw::StyleManager::default().disconnect(old_id);
            }
            if let Some((bus, old_sub)) = accounts_sub.borrow_mut().take() {
                bus.signal_unsubscribe(old_sub);
            }
            let aw = avatar_weak.clone();
            let id = adw::StyleManager::default().connect_dark_notify(move |_| {
                if let Some(a) = aw.upgrade() {
                    a.queue_draw();
                }
            });
            *dark_handler.borrow_mut() = Some(id);

            if let Ok(bus) = gio::bus_get_sync(gio::BusType::System, gio::Cancellable::NONE) {
                let user_path = accounts_user_path();
                let reload_sig = Rc::clone(&reload_avatar);
                let sub = bus.signal_subscribe(
                    Some(ACCOUNTS_BUS_NAME),
                    Some(ACCOUNTS_USER_IFACE),
                    Some("Changed"),
                    Some(&user_path),
                    None,
                    gio::DBusSignalFlags::NONE,
                    move |_, _, _, _, _, _| reload_sig(),
                );
                *accounts_sub.borrow_mut() = Some((bus, sub));
            }
        }
    ));
    avatar.connect_unmap(move |_| {
        if let Some(id) = dark_handler.borrow_mut().take() {
            adw::StyleManager::default().disconnect(id);
        }
        if let Some((bus, sub)) = accounts_sub.borrow_mut().take() {
            bus.signal_unsubscribe(sub);
        }
    });

    let text_box = app_common::make_box(true, 1, "");
    text_box.set_valign(gtk::Align::Center);
    text_box.set_hexpand(true);
    let name_lbl = app_common::make_label(
        &display_name,
        "settings-profile-name",
        false,
        false,
        true,
    );
    name_lbl.set_max_width_chars(1);
    let sub_lbl = app_common::make_label(
        &subtitle,
        "settings-profile-sub",
        false,
        false,
        true,
    );
    sub_lbl.set_max_width_chars(1);
    text_box.append(&name_lbl);
    text_box.append(&sub_lbl);

    let row = app_common::make_box(false, 10, "");
    row.append(&avatar);
    row.append(&text_box);

    let btn = gtk::Button::new();
    btn.add_css_class("settings-profile-card");
    btn.set_child(Some(&row));
    btn.set_tooltip_text(Some("システム情報を開く（右クリックでプロフィール画像を差し替え）"));
    btn.connect_clicked(move |_| on_click());

    let busy = Rc::new(Cell::new(false));
    let active_popover: Rc<RefCell<Option<gtk::Popover>>> = Rc::new(RefCell::new(None));

    let right_click = gtk::GestureClick::builder().button(3).build();
    right_click.set_propagation_phase(gtk::PropagationPhase::Capture);
    right_click.connect_pressed(clone!(
        #[weak]
        btn,
        #[strong]
        active_popover,
        #[strong]
        avatar_pb,
        #[strong]
        busy,
        #[strong]
        reload_avatar,
        move |gesture, _n, x, y| {
            if gesture.current_button() != 3 {
                return;
            }
            gesture.set_state(gtk::EventSequenceState::Claimed);
            let has_custom = avatar_pb.borrow().is_some();
            open_avatar_context_menu(
                &btn,
                &active_popover,
                has_custom,
                &busy,
                &reload_avatar,
                x,
                y,
            );
        }
    ));
    btn.add_controller(right_click);

    let key_ctrl = gtk::EventControllerKey::new();
    key_ctrl.connect_key_pressed(clone!(
        #[weak]
        btn,
        #[strong]
        active_popover,
        #[strong]
        avatar_pb,
        #[strong]
        busy,
        #[strong]
        reload_avatar,
        #[upgrade_or]
        glib::Propagation::Proceed,
        move |_, keyval, _, mods| {
            let shift_f10 = keyval == gtk::gdk::Key::F10
                && mods.contains(gtk::gdk::ModifierType::SHIFT_MASK);
            if keyval != gtk::gdk::Key::Menu && !shift_f10 {
                return glib::Propagation::Proceed;
            }
            let has_custom = avatar_pb.borrow().is_some();
            open_avatar_context_menu(
                &btn,
                &active_popover,
                has_custom,
                &busy,
                &reload_avatar,
                24.0,
                f64::from(btn.height()).max(24.0),
            );
            glib::Propagation::Stop
        }
    ));
    btn.add_controller(key_ctrl);

    btn.connect_unrealize(clone!(
        #[strong]
        active_popover,
        move |_| {
            if let Some(pop) = active_popover.borrow_mut().take() {
                if pop.parent().is_some() {
                    pop.unparent();
                }
            }
        }
    ));

    btn
}

fn rounded_rect(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, radius: f64) {
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let r = radius.min(w / 2.0).min(h / 2.0);
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -PI / 2.0, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, PI / 2.0);
    cr.arc(x + r, y + h - r, r, PI / 2.0, PI);
    cr.arc(x + r, y + r, r, PI, 1.5 * PI);
    cr.close_path();
}

fn draw_desktop_scene(cr: &cairo::Context, w: f64, h: f64, dark: bool) {
    // 1. Wallpaper gradient
    let wp = cairo::LinearGradient::new(0.0, 0.0, w, h);
    if dark {
        wp.add_color_stop_rgb(0.0, 0.11, 0.15, 0.30);
        wp.add_color_stop_rgb(0.52, 0.18, 0.16, 0.38);
        wp.add_color_stop_rgb(1.0, 0.08, 0.22, 0.36);
    } else {
        wp.add_color_stop_rgb(0.0, 0.56, 0.77, 0.99);
        wp.add_color_stop_rgb(0.52, 0.73, 0.74, 0.98);
        wp.add_color_stop_rgb(1.0, 0.92, 0.80, 0.92);
    }
    let _ = cr.set_source(&wp);
    cr.rectangle(0.0, 0.0, w, h);
    let _ = cr.fill();

    // Soft atmospheric glow blob
    let glow = cairo::RadialGradient::new(w * 0.78, h * 0.72, 2.0, w * 0.78, h * 0.72, w * 0.55);
    if dark {
        glow.add_color_stop_rgba(0.0, 0.36, 0.52, 0.95, 0.36);
        glow.add_color_stop_rgba(1.0, 0.36, 0.52, 0.95, 0.0);
    } else {
        glow.add_color_stop_rgba(0.0, 1.0, 1.0, 1.0, 0.48);
        glow.add_color_stop_rgba(1.0, 1.0, 1.0, 1.0, 0.0);
    }
    let _ = cr.set_source(&glow);
    cr.rectangle(0.0, 0.0, w, h);
    let _ = cr.fill();

    // 2. Top menu bar
    if dark {
        cr.set_source_rgba(0.08, 0.09, 0.13, 0.62);
    } else {
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.68);
    }
    cr.rectangle(0.0, 0.0, w, 6.5);
    let _ = cr.fill();

    // Menu bar tiny indicator pill
    if dark {
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.55);
    } else {
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.38);
    }
    rounded_rect(cr, w - 16.0, 2.2, 11.0, 2.2, 1.1);
    let _ = cr.fill();

    // 3. Miniature window with shadow
    let wx = w * 0.14;
    let wy = 14.0;
    let ww = w * 0.72;
    let wh = h - wy - 7.0;
    let sb_w = ww * 0.30;

    cr.set_source_rgba(0.0, 0.0, 0.0, if dark { 0.42 } else { 0.16 });
    rounded_rect(cr, wx, wy + 1.5, ww, wh, 5.0);
    let _ = cr.fill();

    // Window clip
    let _ = cr.save();
    rounded_rect(cr, wx, wy, ww, wh, 5.0);
    cr.clip();

    // Sidebar pane
    if dark {
        cr.set_source_rgba(0.22, 0.23, 0.27, 0.96);
    } else {
        cr.set_source_rgba(0.93, 0.93, 0.95, 0.98);
    }
    cr.rectangle(wx, wy, sb_w, wh);
    let _ = cr.fill();

    // Content pane
    if dark {
        cr.set_source_rgba(0.14, 0.15, 0.18, 0.98);
    } else {
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.99);
    }
    cr.rectangle(wx + sb_w, wy, ww - sb_w, wh);
    let _ = cr.fill();

    // Traffic light dots
    let dots = [
        (0.99, 0.37, 0.34),
        (0.99, 0.74, 0.18),
        (0.16, 0.78, 0.25),
    ];
    for (i, (r, g, b)) in dots.iter().enumerate() {
        cr.set_source_rgb(*r, *g, *b);
        cr.new_sub_path();
        cr.arc(wx + 5.0 + (i as f64) * 4.4, wy + 4.8, 1.35, 0.0, 2.0 * PI);
        let _ = cr.fill();
    }

    // Sidebar divider
    if dark {
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.10);
    } else {
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.08);
    }
    cr.rectangle(wx + sb_w, wy, 0.75, wh);
    let _ = cr.fill();

    // Subtle sidebar row bars
    for i in 0..3 {
        let ry = wy + 11.0 + (i as f64) * 6.5;
        if i == 1 {
            cr.set_source_rgba(0.18, 0.50, 0.98, 0.85);
        } else if dark {
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.16);
        } else {
            cr.set_source_rgba(0.0, 0.0, 0.0, 0.12);
        }
        rounded_rect(cr, wx + 3.5, ry, sb_w - 7.0, 3.6, 1.8);
        let _ = cr.fill();
    }

    // Subtle content cards
    for (cy_off, ch) in [(8.0, 9.0), (20.0, 10.5)] {
        if dark {
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.09);
        } else {
            cr.set_source_rgba(0.0, 0.0, 0.0, 0.055);
        }
        rounded_rect(cr, wx + sb_w + 5.0, wy + cy_off, ww - sb_w - 10.0, ch, 2.5);
        let _ = cr.fill();
    }

    let _ = cr.restore();

    // Miniature window rim
    if dark {
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.18);
    } else {
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.12);
    }
    rounded_rect(cr, wx + 0.4, wy + 0.4, ww - 0.8, wh - 0.8, 4.8);
    cr.set_line_width(0.8);
    let _ = cr.stroke();
}

/// Build a miniature macOS desktop preview card for `"light"`, `"dark"`, or `"auto"`.
pub fn build_appearance_mode_preview(mode: &'static str) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.set_content_width(88);
    area.set_content_height(56);
    area.set_hexpand(true);
    area.add_css_class("appearance-mode-canvas");
    area.set_draw_func(move |_da, cr, w, h| {
        let wf = f64::from(w);
        let hf = f64::from(h);
        if wf <= 1.0 || hf <= 1.0 {
            return;
        }

        let _ = cr.save();
        rounded_rect(cr, 0.0, 0.0, wf, hf, 7.0);
        cr.clip();

        match mode {
            "light" => draw_desktop_scene(cr, wf, hf, false),
            "dark" => draw_desktop_scene(cr, wf, hf, true),
            _ => {
                let mid = (wf / 2.0).round();
                let _ = cr.save();
                cr.rectangle(0.0, 0.0, mid, hf);
                cr.clip();
                draw_desktop_scene(cr, wf, hf, false);
                let _ = cr.restore();

                let _ = cr.save();
                cr.rectangle(mid, 0.0, wf - mid, hf);
                cr.clip();
                draw_desktop_scene(cr, wf, hf, true);
                let _ = cr.restore();

                cr.set_source_rgba(1.0, 1.0, 1.0, 0.45);
                cr.set_line_width(1.0);
                cr.move_to(mid, 0.0);
                cr.line_to(mid, hf);
                let _ = cr.stroke();
            }
        }

        let _ = cr.restore();

        // Outer hairline border
        rounded_rect(cr, 0.5, 0.5, wf - 1.0, hf - 1.0, 6.5);
        cr.set_line_width(1.0);
        cr.set_source_rgba(0.0, 0.0, 0.0, if mode == "dark" { 0.30 } else { 0.14 });
        let _ = cr.stroke();
    });
    area
}

/// Converts `[r, g, b]` in `0..=255` to a normalized 16-bit accent `(top, bot, outline)` triad.
fn accent_pixel_triad([r, g, b]: [u8; 3]) -> ((f64, f64, f64), (f64, f64, f64), (f64, f64, f64)) {
    let rf = f64::from(r) / 255.0;
    let gf = f64::from(g) / 255.0;
    let bf = f64::from(b) / 255.0;
    let top = (
        (rf * 0.85 + 0.15).clamp(0.0, 1.0),
        (gf * 0.85 + 0.15).clamp(0.0, 1.0),
        (bf * 0.85 + 0.15).clamp(0.0, 1.0),
    );
    let bot = (
        (rf * 0.68).clamp(0.0, 1.0),
        (gf * 0.68).clamp(0.0, 1.0),
        (bf * 0.72).clamp(0.0, 1.0),
    );
    let outline = (
        (rf * 0.22 + 0.04).clamp(0.0, 1.0),
        (gf * 0.22 + 0.03).clamp(0.0, 1.0),
        (bf * 0.22 + 0.09).clamp(0.0, 1.0),
    );
    (top, bot, outline)
}

/// Build a preview card comparing smooth iPhone-style squircle icons (`"default"`)
/// with 16-bit console-style pixel art icons (`"pixel-art"`) tinted with the active accent.
pub fn build_app_icon_style_preview<F>(style: &'static str, get_accent_rgb: F) -> gtk::DrawingArea
where
    F: Fn() -> [u8; 3] + 'static,
{
    let area = gtk::DrawingArea::new();
    area.set_content_width(88);
    area.set_content_height(56);
    area.set_hexpand(true);
    area.add_css_class("appearance-mode-canvas");
    area.set_draw_func(move |_da, cr, w, h| {
        let wf = f64::from(w);
        let hf = f64::from(h);
        if wf <= 1.0 || hf <= 1.0 {
            return;
        }

        let accent = get_accent_rgb();
        let accent_triad = accent_pixel_triad(accent);

        let _ = cr.save();
        rounded_rect(cr, 0.0, 0.0, wf, hf, 7.0);
        cr.clip();

        // Soft backdrop matching Appearance mode preview cards
        let bg = cairo::LinearGradient::new(0.0, 0.0, wf, hf);
        if style == "pixel-art" {
            let [r, g, b] = accent;
            bg.add_color_stop_rgb(
                0.0,
                0.09 + f64::from(r) / 255.0 * 0.09,
                0.10 + f64::from(g) / 255.0 * 0.09,
                0.15 + f64::from(b) / 255.0 * 0.12,
            );
            bg.add_color_stop_rgb(
                1.0,
                0.14 + f64::from(r) / 255.0 * 0.12,
                0.13 + f64::from(g) / 255.0 * 0.11,
                0.22 + f64::from(b) / 255.0 * 0.14,
            );
        } else {
            bg.add_color_stop_rgb(0.0, 0.89, 0.92, 0.97);
            bg.add_color_stop_rgb(1.0, 0.78, 0.84, 0.94);
        }
        let _ = cr.set_source(&bg);
        cr.rectangle(0.0, 0.0, wf, hf);
        let _ = cr.fill();

        // Dock-like shelf at bottom
        let shelf_y = hf * 0.56;
        if style == "pixel-art" {
            cr.set_source_rgba(0.06, 0.07, 0.12, 0.72);
            cr.rectangle(6.0, shelf_y, wf - 12.0, hf - shelf_y - 6.0);
            let _ = cr.fill();
            cr.set_source_rgba(
                accent_triad.0.0,
                accent_triad.0.1,
                accent_triad.0.2,
                0.42,
            );
            cr.rectangle(6.0, shelf_y, wf - 12.0, 1.5);
            let _ = cr.fill();
        } else {
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.55);
            rounded_rect(cr, 7.0, shelf_y, wf - 14.0, hf - shelf_y - 6.0, 8.0);
            let _ = cr.fill();
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.70);
            cr.set_line_width(0.8);
            rounded_rect(cr, 7.4, shelf_y + 0.4, wf - 14.8, hf - shelf_y - 6.8, 7.6);
            let _ = cr.stroke();
        }

        let icon_sz = 20.0;
        let gap = 6.0;
        let total_w = icon_sz * 3.0 + gap * 2.0;
        let start_x = ((wf - total_w) / 2.0).round();
        let iy = ((hf - icon_sz) / 2.0).round();

        let default_palettes: [((f64, f64, f64), (f64, f64, f64), (f64, f64, f64)); 3] = [
            // Blue (Files/Mail style)
            ((0.28, 0.66, 1.00), (0.09, 0.38, 0.88), (0.06, 0.14, 0.34)),
            // Orange (Media/Photo style)
            ((1.00, 0.62, 0.24), (0.90, 0.34, 0.10), (0.34, 0.12, 0.08)),
            // Green (Messages/Utility style)
            ((0.36, 0.86, 0.46), (0.14, 0.60, 0.28), (0.08, 0.24, 0.14)),
        ];

        for idx in 0..3 {
            let (top, bot, outline) = if style == "pixel-art" {
                match idx {
                    0 => accent_triad,
                    1 => (
                        (
                            (accent_triad.0.0 * 1.06).min(1.0),
                            (accent_triad.0.1 * 1.06).min(1.0),
                            (accent_triad.0.2 * 1.06).min(1.0),
                        ),
                        (accent_triad.1.0 * 0.90, accent_triad.1.1 * 0.90, accent_triad.1.2 * 0.90),
                        accent_triad.2,
                    ),
                    _ => (
                        (
                            (accent_triad.0.0 * 0.90).clamp(0.0, 1.0),
                            (accent_triad.0.1 * 0.90).clamp(0.0, 1.0),
                            (accent_triad.0.2 * 0.90).clamp(0.0, 1.0),
                        ),
                        (accent_triad.1.0 * 0.78, accent_triad.1.1 * 0.78, accent_triad.1.2 * 0.78),
                        accent_triad.2,
                    ),
                }
            } else {
                default_palettes[idx]
            };
            let ix = start_x + (idx as f64) * (icon_sz + gap);
            if style == "pixel-art" {
                // Crisp Icons8 Color Pixels style: 10×10 grid, flat cel fills synced to
                // the active accent color, 1px dark-accent outline, zero dithering, no drop shadow.
                let p = 2.0;
                let ink = accent_triad.2;
                let dark = (
                    (accent_triad.1.0 * 0.78).clamp(0.0, 1.0),
                    (accent_triad.1.1 * 0.78).clamp(0.0, 1.0),
                    (accent_triad.1.2 * 0.78).clamp(0.0, 1.0),
                );
                let mid = (
                    f64::from(accent[0]) / 255.0,
                    f64::from(accent[1]) / 255.0,
                    f64::from(accent[2]) / 255.0,
                );
                let tint = accent_triad.0;
                let paper = (
                    0.92 + mid.0 * 0.08,
                    0.92 + mid.1 * 0.08,
                    0.92 + mid.2 * 0.08,
                );
                let palette = [ink, dark, mid, tint, paper];
                let sprites: [[&str; 10]; 3] = [
                    // 0: Pixel Folder (standalone Icons8 silhouette)
                    [
                        "00000.....",
                        "0111000000",
                        "0111111110",
                        "0222222220",
                        "0233333320",
                        "0222222220",
                        "0222222220",
                        "0222222220",
                        "0111111110",
                        ".00000000.",
                    ],
                    // 1: Pixel Browser/Globe (chamfered circle)
                    [
                        "...0000...",
                        ".00222200.",
                        ".02233220.",
                        "0221441220",
                        "0234224320",
                        "0234224320",
                        "0221441220",
                        ".01122110.",
                        ".00111100.",
                        "...0000...",
                    ],
                    // 2: Pixel Chat/App Badge (chamfered tile with crisp glyph)
                    [
                        "..000000..",
                        ".02333320.",
                        "0224444220",
                        "0244444420",
                        "0244224420",
                        "0244444420",
                        "0224422220",
                        "0112411110",
                        ".01111110.",
                        "..000000..",
                    ],
                ];
                let grid = sprites[idx];
                for (gy, row) in grid.iter().enumerate() {
                    for (gx, ch) in row.bytes().enumerate() {
                        if ch == b'.' {
                            continue;
                        }
                        let ci = usize::from(ch - b'0');
                        let c = palette[ci];
                        cr.set_source_rgb(c.0, c.1, c.2);
                        cr.rectangle(ix + gx as f64 * p, iy + gy as f64 * p, p, p);
                        let _ = cr.fill();
                    }
                }
            } else {
                // Soft shadow
                cr.set_source_rgba(0.0, 0.0, 0.0, 0.18);
                rounded_rect(cr, ix, iy + 1.5, icon_sz, icon_sz, 5.2);
                let _ = cr.fill();

                // Smooth iPhone-style squircle gradient fill
                let g = cairo::LinearGradient::new(ix, iy, ix, iy + icon_sz);
                g.add_color_stop_rgb(0.0, top.0, top.1, top.2);
                g.add_color_stop_rgb(1.0, bot.0, bot.1, bot.2);
                rounded_rect(cr, ix, iy, icon_sz, icon_sz, 5.2);
                let _ = cr.set_source(&g);
                let _ = cr.fill();

                // Top specular rim
                rounded_rect(cr, ix + 0.5, iy + 0.5, icon_sz - 1.0, icon_sz - 1.0, 4.8);
                cr.set_line_width(0.8);
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.35);
                let _ = cr.stroke();

                // Smooth white symbol
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.94);
                let cx = ix + icon_sz / 2.0;
                let cy = iy + icon_sz / 2.0;
                match idx {
                    0 => {
                        rounded_rect(cr, cx - 5.0, cy - 3.6, 10.0, 7.2, 1.5);
                        let _ = cr.fill();
                    }
                    1 => {
                        cr.new_sub_path();
                        cr.arc(cx, cy, 4.2, 0.0, 2.0 * PI);
                        let _ = cr.fill();
                    }
                    _ => {
                        rounded_rect(cr, cx - 4.8, cy - 3.8, 9.6, 6.2, 2.8);
                        let _ = cr.fill();
                    }
                }
            }
        }

        let _ = cr.restore();

        // Outer hairline border
        rounded_rect(cr, 0.5, 0.5, wf - 1.0, hf - 1.0, 6.5);
        cr.set_line_width(1.0);
        cr.set_source_rgba(
            0.0,
            0.0,
            0.0,
            if style == "pixel-art" { 0.32 } else { 0.14 },
        );
        let _ = cr.stroke();
    });
    area
}

/// Build a preview card comparing Liquid Glass desktop widgets (`"default"`)
/// with Mac OS 9 Platinum & Classic icon-inspired pixel-art desktop widgets (`"pixel-art"`)
/// tinted with the active accent and synchronized with System Settings transparency.
pub fn build_widget_style_preview<F, T>(
    style: &'static str,
    get_accent_rgb: F,
    get_tint: T,
) -> gtk::DrawingArea
where
    F: Fn() -> [u8; 3] + 'static,
    T: Fn() -> f64 + 'static,
{
    let area = gtk::DrawingArea::new();
    area.set_content_width(88);
    area.set_content_height(56);
    area.set_hexpand(true);
    area.add_css_class("appearance-mode-canvas");
    area.set_draw_func(move |_da, cr, w, h| {
        let wf = f64::from(w);
        let hf = f64::from(h);
        if wf <= 1.0 || hf <= 1.0 {
            return;
        }

        let accent = get_accent_rgb();
        let raw_tint = get_tint();
        let t = if raw_tint.is_finite() {
            raw_tint.clamp(0.0, 1.0)
        } else {
            common_glass::DEFAULT_TINT
        };
        let card_alpha = 0.18 + 0.74 * t;
        let weather_alpha = 0.22 + 0.72 * t;
        let clock_face_alpha = 0.30 + 0.66 * t;
        let pixel_border_alpha = 0.58 + 0.42 * t;
        let pixel_shadow_alpha = 0.16 + 0.20 * t;

        let _ = cr.save();
        rounded_rect(cr, 0.0, 0.0, wf, hf, 7.0);
        cr.clip();

        // Backdrop matching Appearance style preview cards
        let bg = cairo::LinearGradient::new(0.0, 0.0, wf, hf);
        if style == "pixel-art" {
            let [r, g, b] = accent;
            bg.add_color_stop_rgb(
                0.0,
                0.28 + f64::from(r) / 255.0 * 0.14,
                0.36 + f64::from(g) / 255.0 * 0.14,
                0.50 + f64::from(b) / 255.0 * 0.18,
            );
            bg.add_color_stop_rgb(
                1.0,
                0.22 + f64::from(r) / 255.0 * 0.12,
                0.30 + f64::from(g) / 255.0 * 0.12,
                0.44 + f64::from(b) / 255.0 * 0.16,
            );
        } else {
            bg.add_color_stop_rgb(0.0, 0.89, 0.92, 0.97);
            bg.add_color_stop_rgb(1.0, 0.78, 0.84, 0.94);
        }
        let _ = cr.set_source(&bg);
        cr.rectangle(0.0, 0.0, wf, hf);
        let _ = cr.fill();

        let card_w = 32.0;
        let card_h = 34.0;
        let gap = 8.0;
        let start_x = ((wf - (card_w * 2.0 + gap)) / 2.0).round();
        let cy = ((hf - card_h) / 2.0).round();
        let left_x = start_x;
        let right_x = start_x + card_w + gap;

        if style == "pixel-art" {
            cr.set_antialias(cairo::Antialias::None);
            let p = 2.0;
            let [pal_ink, pal_shadow, acc, pal_tint, pal_paper] =
                ringo_common::color::icons8_accent_palette(accent);
            let mix_rgb = |a: [u8; 3], b: [u8; 3], amt: f64| -> (f64, f64, f64) {
                let u = amt.clamp(0.0, 1.0);
                (
                    (f64::from(a[0]) * (1.0 - u) + f64::from(b[0]) * u) / 255.0,
                    (f64::from(a[1]) * (1.0 - u) + f64::from(b[1]) * u) / 255.0,
                    (f64::from(a[2]) * (1.0 - u) + f64::from(b[2]) * u) / 255.0,
                )
            };
            // Subtle Mac OS 9 woven desktop pixel pattern behind preview windows
            let weave = mix_rgb([74, 98, 142], pal_shadow, 0.25);
            cr.set_source_rgba(weave.0, weave.1, weave.2, 0.55);
            let mut py = 0.0;
            while py < hf {
                let mut px = 0.0;
                while px < wf {
                    cr.rectangle(px, py, 2.0, 1.0);
                    cr.rectangle(px + 2.0, py + 1.0, 2.0, 1.0);
                    px += 4.0;
                }
                py += 4.0;
            }
            let _ = cr.fill();

            let ink_f = mix_rgb(pal_ink, [16, 17, 22], 0.68);
            let chrome_f = mix_rgb([222, 222, 227], pal_paper, 0.16);
            let stripe_f = mix_rgb([154, 154, 166], pal_tint, 0.14);
            let shade_f = mix_rgb([164, 164, 176], pal_tint, 0.16);
            let well_f = mix_rgb([249, 249, 252], pal_paper, 0.18);
            let acc_f = mix_rgb(acc, acc, 0.0);

            let draw_mac9_mini_window = |x: f64, y: f64, cw: f64, ch: f64, weather_sky: bool| {
                // Hard orthogonal Mac OS 9 window drop shadow
                {
                    let _ = cr.save();
                    cr.push_group();
                    cr.rectangle(x + p, y + p, cw, ch);
                    cr.set_source_rgba(ink_f.0, ink_f.1, ink_f.2, pixel_shadow_alpha);
                    let _ = cr.fill();
                    cr.set_operator(cairo::Operator::Clear);
                    cr.rectangle(x, y, cw, ch);
                    let _ = cr.fill();
                    let _ = cr.pop_group_to_source();
                    let _ = cr.paint();
                    let _ = cr.restore();
                }
                let hdr_h = 8.0;
                let bx = x + 1.0;
                let by = y + 1.0;
                let bw = cw - 2.0;
                let bh = ch - 2.0;

                // Platinum outer frame bevel
                cr.set_source_rgba(chrome_f.0, chrome_f.1, chrome_f.2, (0.45 + 0.55 * t).clamp(card_alpha, 0.98));
                cr.rectangle(bx, by, bw, bh);
                let _ = cr.fill();
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.72 + 0.24 * t);
                cr.rectangle(bx, by, bw, 1.0);
                cr.rectangle(bx, by, 1.0, bh);
                let _ = cr.fill();
                cr.set_source_rgba(shade_f.0, shade_f.1, shade_f.2, 0.70 + 0.25 * t);
                cr.rectangle(bx, by + bh - 1.0, bw, 1.0);
                cr.rectangle(bx + bw - 1.0, by, 1.0, bh);
                let _ = cr.fill();

                // Platinum titlebar pinstripes + Close Box (left) + WindowShade Box (right)
                cr.set_source_rgba(stripe_f.0, stripe_f.1, stripe_f.2, (0.55 + 0.40 * t).min(0.95));
                for sy in [y + 2.0, y + 4.0, y + 6.0] {
                    cr.rectangle(bx + 7.0, sy, (bw - 14.0).max(4.0), 1.0);
                }
                let _ = cr.fill();
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.65 + 0.25 * t);
                for sy in [y + 3.0, y + 5.0] {
                    cr.rectangle(bx + 7.0, sy, (bw - 14.0).max(4.0), 1.0);
                }
                let _ = cr.fill();
                // Left Close Box & Right WindowShade Box
                cr.set_source_rgba(chrome_f.0, chrome_f.1, chrome_f.2, 0.95);
                cr.rectangle(bx + 2.0, y + 2.0, 4.0, 4.0);
                cr.rectangle(bx + bw - 6.0, y + 2.0, 4.0, 4.0);
                let _ = cr.fill();
                cr.set_source_rgba(ink_f.0, ink_f.1, ink_f.2, pixel_border_alpha);
                cr.rectangle(bx + 2.0, y + 2.0, 4.0, 1.0);
                cr.rectangle(bx + 2.0, y + 5.0, 4.0, 1.0);
                cr.rectangle(bx + bw - 6.0, y + 2.0, 4.0, 1.0);
                cr.rectangle(bx + bw - 6.0, y + 4.0, 4.0, 1.0);
                cr.rectangle(bx, y + hdr_h, bw, 1.0);
                let _ = cr.fill();

                // Sunken interior content well
                let wx = bx + 2.0;
                let wy = y + hdr_h + 2.0;
                let ww = (bw - 4.0).max(4.0);
                let wh = (ch - hdr_h - 4.0).max(4.0);
                if weather_sky {
                    let _ = cr.save();
                    cr.rectangle(wx, wy, ww, wh);
                    cr.clip();
                    cr.push_group();
                    cr.set_source_rgb(0.18, 0.45, 0.78);
                    cr.rectangle(wx, wy, ww, 8.0);
                    let _ = cr.fill();
                    cr.set_source_rgb(0.29, 0.60, 0.88);
                    cr.rectangle(wx, wy + 8.0, ww, 8.0);
                    let _ = cr.fill();
                    cr.set_source_rgb(0.44, 0.72, 0.94);
                    cr.rectangle(wx, wy + 16.0, ww, (wh - 16.0).max(0.0));
                    let _ = cr.fill();
                    // 2x2 Bayer dither checkerboard seam
                    cr.set_source_rgb(0.29, 0.60, 0.88);
                    let mut dx = wx;
                    while dx + p <= wx + ww {
                        cr.rectangle(dx, wy + 6.0, p, p);
                        dx += p * 2.0;
                    }
                    cr.set_source_rgb(0.44, 0.72, 0.94);
                    let mut dx2 = wx + p;
                    while dx2 + p <= wx + ww {
                        cr.rectangle(dx2, wy + 14.0, p, p);
                        dx2 += p * 2.0;
                    }
                    let _ = cr.fill();
                    let _ = cr.pop_group_to_source();
                    let _ = cr.paint_with_alpha(weather_alpha);
                    let _ = cr.restore();
                } else {
                    cr.set_source_rgba(well_f.0, well_f.1, well_f.2, card_alpha);
                    cr.rectangle(wx, wy, ww, wh);
                    let _ = cr.fill();
                }
                // Sunken well 1px shadow on top/left & highlight on bottom/right
                cr.set_source_rgba(shade_f.0, shade_f.1, shade_f.2, 0.78);
                cr.rectangle(wx, wy, ww, 1.0);
                cr.rectangle(wx, wy, 1.0, wh);
                let _ = cr.fill();
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.75);
                cr.rectangle(wx, wy + wh - 1.0, ww, 1.0);
                cr.rectangle(wx + ww - 1.0, wy, 1.0, wh);
                let _ = cr.fill();

                // Sharp 1px Mac OS 9 outer black window frame
                cr.set_source_rgba(ink_f.0, ink_f.1, ink_f.2, pixel_border_alpha);
                cr.rectangle(x, y, cw, 1.0);
                cr.rectangle(x, y + ch - 1.0, cw, 1.0);
                cr.rectangle(x, y, 1.0, ch);
                cr.rectangle(x + cw - 1.0, y, 1.0, ch);
                let _ = cr.fill();
            };

            // Left miniature Mac OS 9 Clock window + Watch desk accessory dial (9x9 grid at p=2 -> 18x18)
            draw_mac9_mini_window(left_x, cy, card_w, card_h, false);
            let dial_ox = left_x + 7.0;
            let dial_oy = cy + 12.0;
            let clock_sprite: [&str; 9] = [
                "..00000..",
                ".0WWAAW0.",
                "0WWW0WWW0",
                "0WWW0WWW0",
                "0WWW000W0",
                "0WWWWWWW0",
                "0WWWWWWW0",
                ".0WWWWW0.",
                "..00000..",
            ];
            for (gy, row) in clock_sprite.iter().enumerate() {
                for (gx, ch) in row.bytes().enumerate() {
                    let color = match ch {
                        b'0' => Some((ink_f.0, ink_f.1, ink_f.2, pixel_border_alpha)),
                        b'W' => Some((0.99, 0.99, 1.0, clock_face_alpha)),
                        b'A' => Some((acc_f.0, acc_f.1, acc_f.2, 1.0)),
                        _ => None,
                    };
                    if let Some(c) = color {
                        cr.set_source_rgba(c.0, c.1, c.2, c.3);
                        cr.rectangle(dial_ox + gx as f64 * p, dial_oy + gy as f64 * p, p, p);
                        let _ = cr.fill();
                    }
                }
            }

            // Right miniature Mac OS 9 Weather window + shaded sun/cloud sprite
            draw_mac9_mini_window(right_x, cy, card_w, card_h, true);
            let weather_ox = right_x + 6.0;
            let weather_oy = cy + 12.0;
            let weather_sprite: [&str; 8] = [
                "..YY......",
                ".YYYY.WW..",
                "..YY.WWWW.",
                "....WWWWWW",
                "....SSSSSS",
                "..........",
                ".WW..WWWW.",
                "..........",
            ];
            for (gy, row) in weather_sprite.iter().enumerate() {
                for (gx, ch) in row.bytes().enumerate() {
                    let color = match ch {
                        b'Y' => Some((1.0, 0.84, 0.24)),
                        b'W' => Some((0.99, 0.99, 1.0)),
                        b'S' => Some((0.80, 0.88, 0.96)),
                        _ => None,
                    };
                    if let Some(c) = color {
                        cr.set_source_rgb(c.0, c.1, c.2);
                        cr.rectangle(
                            weather_ox + gx as f64 * p,
                            weather_oy + gy as f64 * p,
                            p,
                            p,
                        );
                        let _ = cr.fill();
                    }
                }
            }
        } else {
            // Left miniature Liquid Glass clock card
            cr.set_source_rgba(0.0, 0.0, 0.0, 0.14);
            rounded_rect(cr, left_x, cy + 1.5, card_w, card_h, 6.0);
            let _ = cr.fill();

            cr.set_source_rgba(1.0, 1.0, 1.0, card_alpha);
            rounded_rect(cr, left_x, cy, card_w, card_h, 6.0);
            let _ = cr.fill();

            rounded_rect(cr, left_x + 0.5, cy + 0.5, card_w - 1.0, card_h - 1.0, 5.5);
            cr.set_line_width(0.8);
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.85);
            let _ = cr.stroke();

            let dcx = left_x + card_w * 0.5;
            let dcy = cy + card_h * 0.5;
            cr.set_source_rgb(0.98, 0.98, 0.99);
            cr.new_sub_path();
            cr.arc(dcx, dcy, 9.5, 0.0, 2.0 * PI);
            let _ = cr.fill();
            cr.set_source_rgba(0.08, 0.09, 0.12, 0.85);
            cr.set_line_width(1.3);
            cr.set_line_cap(cairo::LineCap::Round);
            cr.move_to(dcx, dcy);
            cr.line_to(dcx - 3.6, dcy - 2.6);
            cr.move_to(dcx, dcy);
            cr.line_to(dcx + 4.8, dcy - 3.6);
            let _ = cr.stroke();

            // Right miniature Liquid Glass weather card
            cr.set_source_rgba(0.0, 0.0, 0.0, 0.14);
            rounded_rect(cr, right_x, cy + 1.5, card_w, card_h, 6.0);
            let _ = cr.fill();

            let wg = cairo::LinearGradient::new(right_x, cy, right_x, cy + card_h);
            wg.add_color_stop_rgba(0.0, 0.18, 0.44, 0.68, weather_alpha);
            wg.add_color_stop_rgba(1.0, 0.31, 0.59, 0.84, weather_alpha);
            rounded_rect(cr, right_x, cy, card_w, card_h, 6.0);
            let _ = cr.set_source(&wg);
            let _ = cr.fill();

            rounded_rect(cr, right_x + 0.5, cy + 0.5, card_w - 1.0, card_h - 1.0, 5.5);
            cr.set_line_width(0.8);
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.35);
            let _ = cr.stroke();

            // Sun + smooth cloud + temp pill
            cr.set_source_rgb(1.0, 0.84, 0.25);
            cr.new_sub_path();
            cr.arc(right_x + 11.0, cy + 11.0, 3.6, 0.0, 2.0 * PI);
            let _ = cr.fill();
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.94);
            rounded_rect(cr, right_x + 12.0, cy + 10.5, 13.0, 6.0, 3.0);
            let _ = cr.fill();
            rounded_rect(cr, right_x + 6.0, cy + 23.0, 15.0, 4.0, 2.0);
            let _ = cr.fill();
        }

        let _ = cr.restore();

        // Outer hairline border
        rounded_rect(cr, 0.5, 0.5, wf - 1.0, hf - 1.0, 6.5);
        cr.set_line_width(1.0);
        cr.set_source_rgba(
            0.0,
            0.0,
            0.0,
            if style == "pixel-art" { 0.32 } else { 0.14 },
        );
        let _ = cr.stroke();
    });
    area
}

/// Generate dynamic Liquid Glass surface CSS reacting to `glass-tint` and Matugen `--window-bg-color`.
pub fn build_glass_css(tint: f64) -> String {
    let t = if tint.is_finite() {
        tint.clamp(0.0, 1.0)
    } else {
        common_glass::DEFAULT_TINT
    };
    let light_sidebar_pct = (78.0 + 19.0 * t).round() as u32;
    let light_shell_pct = (91.0 + 8.0 * t).round() as u32;
    let dark_sidebar_pct = (76.0 + 20.0 * t).round() as u32;
    let dark_shell_pct = (89.0 + 9.0 * t).round() as u32;

    format!(
        "/* Dynamic Liquid Glass surface tint for System Settings (t={t:.2}) */\n\
window.macos-system-settings .settings-shell {{\n\
  background-color: color-mix(in srgb, var(--window-bg-color, #f5f5f7) {light_shell_pct}%, transparent);\n\
}}\n\
window.macos-system-settings .settings-sidebar {{\n\
  background-color: color-mix(in srgb, var(--window-bg-color, #f5f5f7) {light_sidebar_pct}%, transparent);\n\
}}\n\
@media (prefers-color-scheme: dark) {{\n\
  window.macos-system-settings .settings-shell {{\n\
    background-color: color-mix(in srgb, var(--window-bg-color, rgb(28, 30, 36)) {dark_shell_pct}%, transparent);\n\
  }}\n\
  window.macos-system-settings .settings-sidebar {{\n\
    background-color: color-mix(in srgb, var(--window-bg-color, rgb(28, 30, 36)) {dark_sidebar_pct}%, transparent);\n\
  }}\n\
}}\n"
    )
}

struct GlassRuntime {
    _provider: gtk::CssProvider,
    _handles: Vec<gio::Settings>,
}

thread_local! {
    static GLASS_RUNTIMES: RefCell<HashMap<usize, GlassRuntime>> = RefCell::new(HashMap::new());
}

/// Install and keep alive the display-scoped dynamic Liquid Glass CSS provider at `USER + 2`.
pub fn install_glass_provider(display: &gtk::gdk::Display) {
    let key = display.as_ptr() as usize;
    let already = GLASS_RUNTIMES.with(|m| m.borrow().contains_key(&key));
    if already {
        return;
    }

    let provider = gtk::CssProvider::new();
    common_glass::bind_color_scheme(display, &provider);

    let pulsar = crate::appearance::pulsar_glass_settings();
    let macos_desktop = common_glass::find_settings("system-settings");

    let read_tint = {
        let pulsar_ref = pulsar.clone();
        let desktop_ref = macos_desktop.clone();
        move || -> f64 {
            if let Some((ref ps, ref keys)) = pulsar_ref {
                if let Some(first) = keys.first() {
                    return ps.double(first);
                }
            }
            if let Some(ref ds) = desktop_ref {
                return ds.double(common_glass::KEY);
            }
            common_glass::DEFAULT_TINT
        }
    };

    let last_css = Rc::new(RefCell::new(String::new()));
    let reload = {
        let provider = provider.clone();
        let last_css = Rc::clone(&last_css);
        let read_tint = read_tint.clone();
        move || {
            let css = build_glass_css(read_tint());
            let mut guard = last_css.borrow_mut();
            if *guard == css {
                return;
            }
            provider.load_from_string(&css);
            *guard = css;
        }
    };

    reload();
    gtk::style_context_add_provider_for_display(
        display,
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_USER + 2,
    );

    let mut handles = Vec::new();
    if let Some((ps, keys)) = pulsar {
        if let Some(first_key) = keys.first().cloned() {
            let reload_cb = reload.clone();
            ps.connect_changed(Some(&first_key), move |_, _| reload_cb());
            let _ = ps.double(&first_key);
        }
        handles.push(ps);
    }
    if let Some(ds) = macos_desktop {
        let reload_cb = reload;
        ds.connect_changed(Some(common_glass::KEY), move |_, _| reload_cb());
        let _ = ds.double(common_glass::KEY);
        handles.push(ds);
    }

    GLASS_RUNTIMES.with(|m| {
        m.borrow_mut().insert(
            key,
            GlassRuntime {
                _provider: provider,
                _handles: handles,
            },
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn parse_left_buttons_respects_order_and_fallback() {
        assert_eq!(
            parse_left_buttons("close,minimize,maximize:"),
            vec!["close", "minimize", "maximize"]
        );
        assert_eq!(
            parse_left_buttons("maximize, close :menu"),
            vec!["maximize", "close"]
        );
        assert_eq!(
            parse_left_buttons(":minimize,maximize,close"),
            vec!["close", "minimize", "maximize"]
        );
        assert_eq!(
            parse_left_buttons("invalid:"),
            vec!["close", "minimize", "maximize"]
        );
    }

    #[test]
    fn build_glass_css_clamps_and_emits_light_and_dark() {
        let low = build_glass_css(-1.0);
        let zero = build_glass_css(0.0);
        assert_eq!(low, zero);
        assert!(zero.contains("78%"));
        assert!(zero.contains("91%"));
        assert!(zero.contains("@media (prefers-color-scheme: dark)"));
        assert!(zero.contains("76%"));
        assert!(zero.contains("89%"));

        let high = build_glass_css(2.5);
        let one = build_glass_css(1.0);
        assert_eq!(high, one);
        assert!(one.contains("97%"));
        assert!(one.contains("99%"));
        assert!(one.contains("96%"));
        assert!(one.contains("98%"));

        assert_eq!(build_glass_css(f64::NAN), build_glass_css(common_glass::DEFAULT_TINT));
    }

    #[test]
    fn sidebar_group_starts_are_valid_panel_ids() {
        let order: HashSet<&str> = crate::schema::SIDEBAR_ORDER.iter().copied().collect();
        for &id in SIDEBAR_GROUP_STARTS {
            assert!(order.contains(id), "unknown sidebar group start: {id}");
        }
        assert!(!SIDEBAR_GROUP_STARTS.contains(&"display"));
    }

    #[test]
    fn parse_os_subtitle_label_reads_name_and_version() {
        assert_eq!(
            parse_os_subtitle_label("NAME=Ringo\nVERSION_ID=\"27.05\"\n"),
            "Ringo 27.05"
        );
        assert_eq!(parse_os_subtitle_label("NAME=\"Ringo\"\n"), "Ringo");
        assert_eq!(parse_os_subtitle_label(""), "Ringo");
    }

    #[test]
    fn compute_cover_dimensions_handles_aspect_ratios_and_limits() {
        assert_eq!(compute_cover_dimensions(1920, 1080, 512, false), Some((911, 512)));
        assert_eq!(compute_cover_dimensions(1080, 1920, 512, false), Some((512, 911)));
        assert_eq!(compute_cover_dimensions(256, 256, 512, false), Some((256, 256)));
        assert_eq!(compute_cover_dimensions(24, 24, 512, true), Some((512, 512)));
        assert_eq!(
            compute_cover_dimensions(20_000, 100, 512, false),
            Some((MAX_COVER_LOAD_DIM, 21))
        );
        assert_eq!(compute_cover_dimensions(0, 100, 512, false), None);
        assert_eq!(compute_cover_dimensions(100, -1, 512, false), None);
        assert_eq!(compute_cover_dimensions(100, 100, 0, false), None);
    }

    #[test]
    fn prepare_avatar_png_crops_rectangular_and_rejects_invalid_files() {
        let dir = std::env::temp_dir().join(format!(
            "ringo-avatar-test-{}-{}",
            std::process::id(),
            TEMP_AVATAR_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("create temp test dir");

        let rect_path = dir.join("wide.png");
        let rect_pb = gdk_pixbuf::Pixbuf::new(gdk_pixbuf::Colorspace::Rgb, true, 8, 1200, 600)
            .expect("create wide pixbuf");
        rect_pb.fill(0x3366_ccff);
        rect_pb
            .savev(&rect_path, "png", &[])
            .expect("save wide png");

        let png = prepare_avatar_png_bytes(&rect_path).expect("prepare wide avatar");
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(png.len() <= ACCOUNTS_MAX_ICON_BYTES);

        let out_path = dir.join("out.png");
        std::fs::write(&out_path, &png).expect("write prepared png");
        let (_fmt, out_w, out_h) = gdk_pixbuf::Pixbuf::file_info(&out_path).expect("read png info");
        assert_eq!((out_w, out_h), (512, 512));

        let display_pb = load_avatar_pixbuf_from_paths(&[
            dir.join("missing.png"),
            rect_path.clone(),
        ])
        .expect("load display avatar");
        assert_eq!(
            (display_pb.width(), display_pb.height()),
            (AVATAR_DISPLAY_SIZE, AVATAR_DISPLAY_SIZE)
        );

        let small_path = dir.join("small.png");
        let small_pb = gdk_pixbuf::Pixbuf::new(gdk_pixbuf::Colorspace::Rgb, false, 8, 96, 96)
            .expect("create small pixbuf");
        small_pb.fill(0xff88_00ff);
        small_pb
            .savev(&small_path, "png", &[])
            .expect("save small png");
        let small_png = prepare_avatar_png_bytes(&small_path).expect("prepare small avatar");
        let small_out = dir.join("small-out.png");
        std::fs::write(&small_out, &small_png).expect("write small png");
        let (_fmt, sw, sh) = gdk_pixbuf::Pixbuf::file_info(&small_out).expect("small png info");
        assert_eq!((sw, sh), (96, 96));

        let invalid_path = dir.join("not-an-image.txt");
        std::fs::write(&invalid_path, b"hello world").expect("write text file");
        assert!(prepare_avatar_png_bytes(&invalid_path).is_err());
        assert!(prepare_avatar_png_bytes(&dir.join("nonexistent.png")).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn temp_file_guard_and_face_write_cleanup_properly() {
        let dir = std::env::temp_dir().join(format!(
            "ringo-avatar-io-{}-{}",
            std::process::id(),
            TEMP_AVATAR_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");

        let dropped_path = {
            let guard = write_unique_temp_file(&dir, "probe", b"abc").expect("write temp");
            let p = guard.path().to_path_buf();
            assert!(p.is_file());
            assert_eq!(std::fs::read(&p).expect("read temp"), b"abc");
            p
        };
        assert!(!dropped_path.exists());

        let face = dir.join(".face");
        write_face_file(&face, b"png-bytes").expect("write face");
        assert_eq!(std::fs::read(&face).expect("read face"), b"png-bytes");
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .expect("read dir")
            .filter_map(Result::ok)
            .map(|e| e.file_name())
            .collect();
        assert_eq!(leftovers.len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
