//! Reusable macOS App Store GTK4 widgets, async image loaders, and dialogs.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;

use adw::prelude::*;

use crate::flatpak;
use crate::flathub;
use crate::model::{AppEntry, AppPrefs, InstallScope, RemoteInfo};
use crate::ui::StoreController;

thread_local! {
    /// In-memory decoded icon texture cache (key = path string) for instant 60fps scrolling.
    static ICON_TEX_CACHE: RefCell<HashMap<String, gtk::gdk::Texture>> = RefCell::new(HashMap::new());
}

/// Build an app icon widget of `size`×`size` px (instant local cache -> icon theme -> async remote -> placeholder).
pub fn make_app_icon(app: &AppEntry, size: i32) -> gtk::Widget {
    let img = gtk::Image::new();
    img.set_pixel_size(size);
    img.add_css_class("app-store-app-icon");

    if let Some(ref path) = app.local_icon_path {
        if let Some(tex) = load_cached_icon_texture(path) {
            img.set_paintable(Some(&tex));
            return img.upcast();
        }
    }

    if let Some(ref stock) = app.stock_icon {
        if let Some(disp) = gtk::gdk::Display::default() {
            let theme = gtk::IconTheme::for_display(&disp);
            if theme.has_icon(stock) {
                img.set_icon_name(Some(stock));
                return img.upcast();
            }
        }
    }

    // Fallback generic icon first, then fetch remote icon asynchronously if available.
    img.set_icon_name(Some("application-x-executable"));
    if let Some(url) = app.remote_icon_url.clone() {
        let weak = img.downgrade();
        spawn_image_fetch(url, move |path| {
            let Some(img) = weak.upgrade() else {
                return;
            };
            if let Some(tex) = load_cached_icon_texture(&path) {
                img.set_paintable(Some(&tex));
            }
        });
    }
    img.upcast()
}

fn load_cached_icon_texture(path: &Path) -> Option<gtk::gdk::Texture> {
    let key = path.to_string_lossy().into_owned();
    if let Some(tex) = ICON_TEX_CACHE.with(|c| c.borrow().get(&key).cloned()) {
        return Some(tex);
    }
    let tex = gtk::gdk::Texture::from_filename(path).ok()?;
    ICON_TEX_CACHE.with(|c| {
        let mut guard = c.borrow_mut();
        if guard.len() > 600 {
            guard.clear();
        }
        guard.insert(key, tex.clone());
    });
    Some(tex)
}

/// Spawn a background download (or immediate disk-cache hit) and invoke `on_ready` on the GTK main thread.
pub fn spawn_image_fetch<F>(url: String, on_ready: F)
where
    F: FnOnce(std::path::PathBuf) + 'static,
{
    let cached = flathub::cached_media_path(&url);
    if cached.is_file() && std::fs::metadata(&cached).map(|m| m.len() > 64).unwrap_or(false) {
        on_ready(cached);
        return;
    }

    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(flathub::fetch_media_blocking(&url));
    });

    let mut cb = Some(on_ready);
    glib::timeout_add_local(std::time::Duration::from_millis(60), move || {
        match rx.try_recv() {
            Ok(Some(path)) => {
                if let Some(f) = cb.take() {
                    f(path);
                }
                glib::ControlFlow::Break
            }
            Ok(None) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                glib::ControlFlow::Break
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
        }
    });
}

/// Build an async rounded screenshot `gtk::Picture` container with fixed dimensions.
pub fn make_async_picture(
    url: Option<String>,
    width: i32,
    height: i32,
    cover: bool,
    extra_css: &str,
) -> gtk::Box {
    let frame = app_common::make_box(true, 0, extra_css);
    frame.set_size_request(width, height);
    frame.set_overflow(gtk::Overflow::Hidden);

    let pic = gtk::Picture::new();
    pic.set_hexpand(true);
    pic.set_vexpand(true);
    pic.set_can_shrink(true);
    pic.set_content_fit(if cover {
        gtk::ContentFit::Cover
    } else {
        gtk::ContentFit::Contain
    });
    frame.append(&pic);

    if let Some(url) = url {
        let weak = pic.downgrade();
        spawn_image_fetch(url, move |path| {
            let Some(pic) = weak.upgrade() else {
                return;
            };
            if let Ok(tex) = gtk::gdk::Texture::from_filename(&path) {
                pic.set_paintable(Some(&tex));
            }
        });
    }
    frame
}

/// Create the macOS App Store capsule action button ("入手" / "開く" / "更新" / "処理中…") for an app.
pub fn make_action_button(
    app: &AppEntry,
    ctrl: &Rc<StoreController>,
    style_class: &str,
) -> gtk::Button {
    let snap = ctrl.catalog.borrow();
    let is_busy = ctrl.is_app_busy(&app.id);
    let installed = snap.installed.get(&app.id).cloned();
    let has_update = snap.update_for(&app.id).is_some();
    drop(snap);

    let (label, sensitive) = if is_busy {
        ("処理中…", false)
    } else if has_update {
        ("更新", true)
    } else if installed.is_some() {
        ("開く", true)
    } else {
        ("入手", true)
    };

    let btn = gtk::Button::with_label(label);
    btn.add_css_class(style_class);
    btn.set_valign(gtk::Align::Center);
    btn.set_sensitive(sensitive);

    let app_id = app.id.clone();
    let app_name = app.name.clone();
    let remote = app.remote.clone();
    let ctrl_c = Rc::clone(ctrl);
    btn.connect_clicked(move |_| {
        let snap = ctrl_c.catalog.borrow();
        let inst = snap.installed.get(&app_id).cloned();
        let upd = snap.update_for(&app_id).cloned();
        drop(snap);

        if let Some(u) = upd {
            ctrl_c.start_update(u.id, app_name.clone(), u.scope);
        } else if let Some(i) = inst {
            ctrl_c.launch_app(&i.id, i.scope);
        } else {
            let scope = ctrl_c.prefs.borrow().default_scope;
            ctrl_c.start_install(app_id.clone(), app_name.clone(), remote.clone(), scope);
        }
    });

    btn
}

/// Create a compact macOS App Store lockup tile (50px icon + title/summary + Get/Open capsule + hairline separator).
pub fn make_app_lockup(app: &AppEntry, ctrl: &Rc<StoreController>) -> gtk::Box {
    let wrap = app_common::make_box(true, 0, "app-store-lockup-wrap");
    wrap.set_hexpand(true);
    wrap.set_size_request(236, -1);

    let row = app_common::make_box(false, 12, "app-store-lockup");
    row.set_hexpand(true);
    row.set_valign(gtk::Align::Center);

    let icon = make_app_icon(app, 50);
    icon.set_valign(gtk::Align::Center);
    row.append(&icon);

    let meta = app_common::make_box(true, 2, "");
    meta.set_hexpand(true);
    meta.set_valign(gtk::Align::Center);

    let title_row = app_common::make_box(false, 4, "");
    title_row.set_valign(gtk::Align::Center);
    let title = app_common::make_label(&app.name, "app-store-lockup-title", false, false, true);
    title.set_hexpand(true);
    title.set_max_width_chars(1);
    title_row.append(&title);
    if app.verified {
        let badge = gtk::Image::from_icon_name("emblem-ok-symbolic");
        badge.add_css_class("app-store-verified-icon");
        badge.set_tooltip_text(Some("Flathub 認証済み開発元"));
        title_row.append(&badge);
    }
    meta.append(&title_row);

    let sub_text = if !app.summary.is_empty() {
        app.summary.as_str()
    } else if !app.developer.is_empty() {
        app.developer.as_str()
    } else {
        app.primary_category().title()
    };
    let sub = app_common::make_label(sub_text, "app-store-lockup-sub", false, false, true);
    sub.set_hexpand(true);
    sub.set_max_width_chars(1);
    meta.append(&sub);

    row.append(&meta);

    let btn = make_action_button(app, ctrl, "app-store-get");
    row.append(&btn);

    // Click anywhere on lockup (except action button) to open product page
    let gesture = gtk::GestureClick::new();
    let app_id = app.id.clone();
    let ctrl_c = Rc::clone(ctrl);
    gesture.connect_released(move |_, _, _, _| {
        ctrl_c.open_app_detail(&app_id);
    });
    meta.add_controller(gesture);

    let icon_click = gtk::GestureClick::new();
    let app_id2 = app.id.clone();
    let ctrl_c2 = Rc::clone(ctrl);
    icon_click.connect_released(move |_, _, _, _| {
        ctrl_c2.open_app_detail(&app_id2);
    });
    icon.add_controller(icon_click);

    wrap.append(&row);
    let sep = app_common::make_box(false, 0, "app-store-lockup-sep");
    wrap.append(&sep);
    wrap
}

/// Create a graphical visual showcase card (16:9 screenshot banner on top + lockup footer).
pub fn make_visual_preview_card(app: &AppEntry, ctrl: &Rc<StoreController>) -> gtk::Box {
    make_visual_preview_card_with_width(app, ctrl, 296, false)
}

/// Create a responsive graphical visual showcase card for FlowBox grids.
pub fn make_visual_preview_card_responsive(app: &AppEntry, ctrl: &Rc<StoreController>) -> gtk::Box {
    make_visual_preview_card_with_width(app, ctrl, 236, true)
}

fn make_visual_preview_card_with_width(
    app: &AppEntry,
    ctrl: &Rc<StoreController>,
    min_width: i32,
    hexpand: bool,
) -> gtk::Box {
    let card = app_common::make_box(true, 0, "app-store-visual-card");
    card.set_size_request(min_width, 242);
    card.set_hexpand(hexpand);
    card.set_overflow(gtk::Overflow::Hidden);

    let thumb_url = app.primary_screenshot_thumb().map(str::to_string);
    let media = make_async_picture(thumb_url, min_width, 166, true, "app-store-visual-media");
    media.set_hexpand(true);
    card.append(&media);

    let footer = app_common::make_box(false, 10, "");
    footer.set_margin_start(12);
    footer.set_margin_end(12);
    footer.set_margin_top(10);
    footer.set_margin_bottom(10);
    footer.set_valign(gtk::Align::Center);

    let icon = make_app_icon(app, 42);
    footer.append(&icon);

    let text = app_common::make_box(true, 2, "");
    text.set_hexpand(true);
    text.set_valign(gtk::Align::Center);

    let title_row = app_common::make_box(false, 4, "");
    let title = app_common::make_label(&app.name, "app-store-lockup-title", false, false, true);
    title.set_hexpand(true);
    title.set_max_width_chars(1);
    title_row.append(&title);
    if app.verified {
        let v = gtk::Image::from_icon_name("emblem-ok-symbolic");
        v.add_css_class("app-store-verified-icon");
        title_row.append(&v);
    }
    text.append(&title_row);

    let sub = app_common::make_label(&app.summary, "app-store-lockup-sub", false, false, true);
    sub.set_hexpand(true);
    sub.set_max_width_chars(1);
    text.append(&sub);
    footer.append(&text);

    let btn = make_action_button(app, ctrl, "app-store-get");
    footer.append(&btn);
    card.append(&footer);

    // Click media or text to open detail page
    for target in [media.upcast::<gtk::Widget>(), text.upcast(), icon] {
        let click = gtk::GestureClick::new();
        let app_id = app.id.clone();
        let ctrl_c = Rc::clone(ctrl);
        click.connect_released(move |_, _, _, _| {
            ctrl_c.open_app_detail(&app_id);
        });
        target.add_controller(click);
    }

    card
}

/// Build a macOS App Store section header with optional "すべて見る" button.
pub fn make_section_header(
    title: &str,
    subtitle: Option<&str>,
    see_all: Option<Box<dyn Fn()>>,
) -> gtk::Box {
    let header = app_common::make_box(false, 8, "app-store-section-header");
    header.set_margin_bottom(10);

    let left = app_common::make_box(true, 2, "");
    left.set_hexpand(true);
    left.append(&app_common::make_label(
        title,
        "app-store-section-title",
        false,
        false,
        true,
    ));
    if let Some(sub) = subtitle {
        left.append(&app_common::make_label(
            sub,
            "app-store-section-sub",
            false,
            false,
            true,
        ));
    }
    header.append(&left);

    if let Some(cb) = see_all {
        let btn = gtk::Button::with_label("すべて見る");
        btn.add_css_class("app-store-see-all");
        btn.set_valign(gtk::Align::Center);
        btn.connect_clicked(move |_| cb());
        header.append(&btn);
    }

    header
}

/// Open a full-size screenshot lightbox dialog.
pub fn open_screenshot_lightbox(
    parent: &adw::ApplicationWindow,
    url: &str,
    caption: Option<&str>,
) {
    let dlg = adw::Dialog::builder()
        .title(caption.unwrap_or("スクリーンショット"))
        .content_width(960)
        .content_height(640)
        .build();

    let tv = adw::ToolbarView::new();
    let hb = adw::HeaderBar::new();
    tv.add_top_bar(&hb);

    let body = app_common::make_box(true, 10, "");
    body.set_margin_start(16);
    body.set_margin_end(16);
    body.set_margin_top(8);
    body.set_margin_bottom(16);

    let pic_box = make_async_picture(
        Some(url.to_string()),
        -1,
        -1,
        false,
        "app-store-screenshot-frame",
    );
    pic_box.set_vexpand(true);
    pic_box.set_hexpand(true);
    body.append(&pic_box);

    if let Some(cap) = caption {
        let lbl = app_common::make_label(cap, "app-store-page-subtitle", true, false, false);
        lbl.set_halign(gtk::Align::Center);
        body.append(&lbl);
    }

    tv.set_content(Some(&body));
    dlg.set_child(Some(&tv));
    dlg.present(Some(parent));
}

/// Repositories management dialog (`Ctrl+.`).
pub fn show_repositories_dialog(ctrl: &Rc<StoreController>) {
    let dlg = adw::Dialog::builder()
        .title("ソフトウェアリポジトリ")
        .content_width(580)
        .content_height(520)
        .build();

    let tv = adw::ToolbarView::new();
    let hb = adw::HeaderBar::new();
    let refresh_btn = gtk::Button::with_label("カタログを再取得");
    refresh_btn.add_css_class("app-store-get");
    {
        let ctrl_c = Rc::clone(ctrl);
        let dlg_c = dlg.clone();
        refresh_btn.connect_clicked(move |_| {
            dlg_c.close();
            ctrl_c.refresh_catalog_from_network();
        });
    }
    hb.pack_end(&refresh_btn);
    tv.add_top_bar(&hb);

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_vexpand(true);
    let content = app_common::make_box(true, 16, "");
    content.set_margin_start(20);
    content.set_margin_end(20);
    content.set_margin_top(14);
    content.set_margin_bottom(20);

    let list_group = adw::PreferencesGroup::builder()
        .title("設定済みの Flatpak リモート")
        .description("リモートの追加・削除は /etc/nixos/flatpak-apps.json と nixos-rebuild switch で宣言的に反映されます。")
        .build();

    let (remotes, builtin_remotes): (Vec<RemoteInfo>, std::collections::HashSet<String>) = {
        let snap = ctrl.catalog.borrow();
        (snap.remotes.clone(), snap.builtin_remotes.clone())
    };
    if remotes.is_empty() {
        let empty = adw::ActionRow::builder()
            .title("リポジトリが見つかりません")
            .subtitle("下から Flathub 等を追加できます")
            .build();
        list_group.add(&empty);
    } else {
        for r in remotes {
            let is_builtin = builtin_remotes.contains(&r.name);
            let row = adw::ActionRow::builder()
                .title(&r.title)
                .subtitle(&format!("{} · {} ({})", r.name, r.scope.label_ja(), r.url))
                .build();
            let sw = gtk::Switch::new();
            sw.set_active(!r.disabled);
            sw.set_valign(gtk::Align::Center);
            let rname = r.name.clone();
            let rscope = r.scope;
            let ctrl_c = Rc::clone(ctrl);
            sw.connect_state_set(move |_, active| {
                match flatpak::set_remote_enabled(&rname, rscope, active) {
                    Ok(()) => ctrl_c.reload_state_async(false),
                    Err(e) => app_common::show_error_dialog(Some(&ctrl_c.window), "リモート設定エラー", &e),
                }
                glib::Propagation::Proceed
            });
            row.add_suffix(&sw);

            let del_btn = gtk::Button::from_icon_name("user-trash-symbolic");
            del_btn.add_css_class("flat");
            del_btn.set_valign(gtk::Align::Center);
            if is_builtin {
                del_btn.set_sensitive(false);
                del_btn.set_tooltip_text(Some("既定リモートは NixOS 構成で必須のため削除できません"));
            } else {
                del_btn.set_tooltip_text(Some("宣言的にリポジトリを削除"));
                let rname_del = r.name.clone();
                let rscope_del = r.scope;
                let ctrl_del = Rc::clone(ctrl);
                let dlg_del = dlg.clone();
                del_btn.connect_clicked(move |_| {
                    let confirm = adw::AlertDialog::new(
                        Some("リポジトリを宣言的に削除しますか？"),
                        Some(&format!(
                            "Flatpak リモート「{rname_del}」({}) を /etc/nixos/flatpak-apps.json から削除し、nixos-rebuild switch で反映します。",
                            rscope_del.label_ja()
                        )),
                    );
                    confirm.add_response("cancel", "キャンセル");
                    confirm.add_response("delete", "宣言的に削除");
                    confirm.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
                    let rn = rname_del.clone();
                    let cc = Rc::clone(&ctrl_del);
                    let dc = dlg_del.clone();
                    confirm.connect_response(None, move |_, resp| {
                        if resp == "delete" {
                            dc.close();
                            cc.start_remove_remote(rn.clone(), rscope_del);
                        }
                    });
                    confirm.present(Some(&ctrl_del.window));
                });
            }
            row.add_suffix(&del_btn);
            list_group.add(&row);
        }
    }
    content.append(&list_group);

    // Add remote section
    let add_group = adw::PreferencesGroup::builder()
        .title("新しいリポジトリを宣言追加")
        .description("例: 名前 `flathub-beta` / URL `https://flathub.org/beta-repo/flathub-beta.flatpakrepo`")
        .build();
    let name_row = adw::EntryRow::builder().title("リモート名").build();
    let url_row = adw::EntryRow::builder().title("リポジトリ URL (.flatpakrepo)").build();
    let remote_scope_model = gtk::StringList::new(&["ユーザー", "システム"]);
    let remote_scope_row = adw::ComboRow::builder()
        .title("スコープ")
        .model(&remote_scope_model)
        .selected(if ctrl.prefs.borrow().default_scope == InstallScope::User { 0 } else { 1 })
        .build();
    add_group.add(&name_row);
    add_group.add(&url_row);
    add_group.add(&remote_scope_row);

    let add_btn = gtk::Button::with_label("宣言的に追加");
    add_btn.add_css_class("app-store-cta-primary");
    add_btn.set_halign(gtk::Align::End);
    add_btn.set_margin_top(8);
    {
        let ctrl_c = Rc::clone(ctrl);
        let dlg_c = dlg.clone();
        add_btn.connect_clicked(move |_| {
            let n = name_row.text().trim().to_string();
            let u = url_row.text().trim().to_string();
            if n.is_empty() || u.is_empty() {
                app_common::show_error_dialog(
                    Some(&ctrl_c.window),
                    "入力不足",
                    "リモート名と URL の両方を入力してください。",
                );
                return;
            }
            let scope = if remote_scope_row.selected() == 0 {
                InstallScope::User
            } else {
                InstallScope::System
            };
            dlg_c.close();
            ctrl_c.start_add_remote(n, u, scope);
        });
    }
    content.append(&add_group);
    content.append(&add_btn);

    scroll.set_child(Some(&content));
    tv.set_content(Some(&scroll));
    dlg.set_child(Some(&tv));
    dlg.present(Some(&ctrl.window));
}

/// Preferences dialog (`Ctrl+,`).
pub fn show_preferences_dialog(ctrl: &Rc<StoreController>) {
    let dlg = adw::Dialog::builder()
        .title("環境設定")
        .content_width(520)
        .content_height(540)
        .build();

    let tv = adw::ToolbarView::new();
    tv.add_top_bar(&adw::HeaderBar::new());

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_vexpand(true);
    scroll.set_hscrollbar_policy(gtk::PolicyType::Never);

    let content = app_common::make_box(true, 16, "");
    content.set_margin_start(20);
    content.set_margin_end(20);
    content.set_margin_top(14);
    content.set_margin_bottom(20);

    let prefs = ctrl.prefs.borrow().clone();

    let general = adw::PreferencesGroup::builder()
        .title("インストールとカタログ")
        .build();

    let scope_model = gtk::StringList::new(&["ユーザー (推奨)", "システム全体"]);
    let scope_row = adw::ComboRow::builder()
        .title("既定のインストール先")
        .subtitle("新規アプリの宣言先スコープ（反映には管理者認証と nixos-rebuild switch が必要）")
        .model(&scope_model)
        .selected(if prefs.default_scope == InstallScope::User { 0 } else { 1 })
        .build();
    {
        let ctrl_c = Rc::clone(ctrl);
        scope_row.connect_selected_notify(move |r| {
            let mut p: AppPrefs = ctrl_c.prefs.borrow().clone();
            p.default_scope = if r.selected() == 0 {
                InstallScope::User
            } else {
                InstallScope::System
            };
            flatpak::save_prefs(&p);
            *ctrl_c.prefs.borrow_mut() = p;
        });
    }
    general.add(&scope_row);

    let online_row = adw::SwitchRow::builder()
        .title("Flathub 注目・人気コレクションを取得")
        .subtitle("「見つける」画面にトレンド・人気ランキング・今日のアプリを表示")
        .active(prefs.online_collections)
        .build();
    {
        let ctrl_c = Rc::clone(ctrl);
        online_row.connect_active_notify(move |r| {
            let mut p = ctrl_c.prefs.borrow().clone();
            p.online_collections = r.is_active();
            flatpak::save_prefs(&p);
            *ctrl_c.prefs.borrow_mut() = p;
        });
    }
    general.add(&online_row);

    let rt_row = adw::SwitchRow::builder()
        .title("ランタイム更新を常に表示")
        .subtitle("アップデート画面で Flatpak ランタイムも展開表示する")
        .active(prefs.show_runtime_updates)
        .build();
    {
        let ctrl_c = Rc::clone(ctrl);
        rt_row.connect_active_notify(move |r| {
            let mut p = ctrl_c.prefs.borrow().clone();
            p.show_runtime_updates = r.is_active();
            flatpak::save_prefs(&p);
            *ctrl_c.prefs.borrow_mut() = p;
            ctrl_c.refresh_current_view();
        });
    }
    general.add(&rt_row);
    content.append(&general);

    // Declarative NixOS management summary
    let decl_group = adw::PreferencesGroup::builder()
        .title("NixOS 宣言的管理")
        .description("インストール・アンインストール・リモート編集は flatpak-apps.json と nixos-rebuild switch を通して反映されます。")
        .build();
    let nix_dir = crate::declarative::nixos_dir();
    let (_target, profile_label) = crate::declarative::resolve_flake_target(&nix_dir);
    let (added, excluded, remotes_n) = ctrl.catalog.borrow().manifest_counts;
    let manifest_row = adw::ActionRow::builder()
        .title("マニフェストファイル")
        .subtitle(&format!("{} · {profile_label}", crate::declarative::manifest_path(&nix_dir).display()))
        .build();
    decl_group.add(&manifest_row);
    let counts_row = adw::ActionRow::builder()
        .title("ストア管理状態")
        .subtitle(&format!("追加アプリ {added} 件 · 除外アプリ {excluded} 件 · 追加リモート {remotes_n} 件"))
        .build();
    decl_group.add(&counts_row);
    content.append(&decl_group);

    // Cache management
    let cache_group = adw::PreferencesGroup::builder()
        .title("ストレージとキャッシュ")
        .build();
    let size_text = flathub::format_bytes(flathub::cache_size_bytes());
    let cache_row = adw::ActionRow::builder()
        .title("スクリーンショット・カタログキャッシュ")
        .subtitle(&format!("現在の使用量: {size_text}"))
        .build();
    let clear_btn = gtk::Button::with_label("キャッシュを削除");
    clear_btn.add_css_class("app-store-get");
    clear_btn.set_valign(gtk::Align::Center);
    {
        let row_c = cache_row.clone();
        clear_btn.connect_clicked(move |_| {
            if flathub::clear_cache().is_ok() {
                row_c.set_subtitle("現在の使用量: 0 B (削除完了)");
            }
        });
    }
    cache_row.add_suffix(&clear_btn);
    cache_group.add(&cache_row);
    content.append(&cache_group);

    scroll.set_child(Some(&content));
    tv.set_content(Some(&scroll));
    dlg.set_child(Some(&tv));
    dlg.present(Some(&ctrl.window));
}

/// About dialog.
pub fn show_about_dialog(parent: &adw::ApplicationWindow) {
    let about = adw::AboutDialog::builder()
        .application_name("ソフトウェア")
        .application_icon("org.ringo.Software")
        .developer_name("Ringo Desktop")
        .version(env!("CARGO_PKG_VERSION"))
        .comments("Rust + GTK4/libadwaita で構築された macOS App Store 風の Ringo 標準ストアアプリ（GNOME Software 非依存）")
        .license_type(gtk::License::MitX11)
        .build();
    about.present(Some(parent));
}
