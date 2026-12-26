//! Ringo Welcome Tour (`org.ringo.Tour`) — Graphical first-boot onboarding & usage guide.
//!
//! Launches automatically on a user's first graphical login via
//! `ringo-tour-firstboot.service` (`--first-boot`) and remains accessible anytime from
//! Spotlight or the application launcher (`Ringo ツアーガイド`).

mod artwork;
mod content;

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::rc::Rc;

use adw::prelude::*;
use common_glass as glass;

use crate::artwork::{HeroScene, build_hero_canvas};
use crate::content::{
    AI_PROMPT_EXAMPLES, DESKTOP_SHORTCUTS, DESKTOP_USAGE_CARDS, FIRST_BOOT_STEPS, FeatureCard,
    INSTALL_APP_PROMPT, MANUAL_INSTALL_CARD, MANUAL_MAINTENANCE_CARDS, ManualCard, PromptExample,
    RINGO_FEATURES, SLIDES, ScreenshotSpec, SlideHeader,
};

const APP_ID: &str = "org.ringo.Tour";
const ASSETS_DIR_ENV: &str = "RINGO_TOUR_ASSETS_DIR";
const STYLE_CSS: &str = include_str!("style.css");
const GLASS_SELECTORS: &[&str] = &["window.ringo-tour-window"];
const GLASS_LIGHT_RGB: (u8, u8, u8) = (246, 246, 248);
const GLASS_DARK_RGB: (u8, u8, u8) = (26, 29, 38);

const SETTINGS_BIN: &str = "/run/current-system/sw/bin/nixos-system-settings";
const SOFTWARE_BIN: &str = "/run/current-system/sw/bin/ringo-software";
const MANAGER_BIN: &str = "/run/current-system/sw/bin/system-manager";
const TERMINAL_BIN: &str = "/run/current-system/sw/bin/ringo-terminal";
const CLAUDE_BIN: &str = "/run/current-system/sw/bin/claude-desktop";
const CODEX_BIN: &str = "/run/current-system/sw/bin/chatgpt";
const ANTIGRAVITY_BIN: &str = "/run/current-system/sw/bin/antigravity";

#[derive(Debug, Clone, Copy)]
struct LaunchOptions {
    first_boot: bool,
    smoke_test: bool,
    initial_slide: usize,
}

fn state_marker_path() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("ringo-tour").join("completed")
}

fn is_tour_completed() -> bool {
    state_marker_path().is_file()
}

fn mark_tour_completed() {
    let p = state_marker_path();
    if let Some(parent) = p.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(&p, "completed=1\n");
}

fn clear_tour_completed() {
    let p = state_marker_path();
    let _ = fs::remove_file(p);
}

fn resolve_assets_dir() -> Option<PathBuf> {
    if let Some(env_dir) = std::env::var_os(ASSETS_DIR_ENV).filter(|v| !v.is_empty()) {
        let p = PathBuf::from(env_dir);
        if p.is_dir() {
            return Some(p);
        }
    }
    let candidates = [
        "/run/current-system/sw/share/ringo-tour/screenshots",
        "desktop/ringo/apps/ringo-tour/screenshots",
        "../ringo-tour/screenshots",
    ];
    for c in candidates {
        let p = PathBuf::from(c);
        if p.is_dir() {
            return Some(p);
        }
    }
    None
}

fn resolve_bin(preferred: &str, fallback: &str) -> String {
    if Path::new(preferred).is_file() {
        preferred.to_string()
    } else {
        fallback.to_string()
    }
}

fn spawn_detached(
    parent: &adw::ApplicationWindow,
    title: &str,
    preferred: &str,
    fallback: &str,
    args: &[&str],
    workdir: Option<&str>,
) {
    let bin = resolve_bin(preferred, fallback);
    let mut cmd = Command::new(&bin);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(dir) = workdir {
        if Path::new(dir).is_dir() {
            cmd.current_dir(dir);
        }
    }
    if let Err(err) = cmd.spawn() {
        app_common::show_error_dialog(
            Some(parent),
            &format!("{title} を起動できませんでした"),
            &format!("実行コマンド: {bin}\n詳細: {err}"),
        );
    }
}

fn copy_to_clipboard(text: &str) {
    if let Some(display) = gtk::gdk::Display::default() {
        display.clipboard().set_text(text);
    }
}

fn install_style(display: Option<&gtk::gdk::Display>) -> Result<(), String> {
    app_common::validate_css(STYLE_CSS)
        .map_err(|errs| format!("CSS parse error: {}", errs.join("; ")))?;
    if let Some(disp) = display {
        let provider = gtk::CssProvider::new();
        glass::bind_color_scheme(disp, &provider);
        provider.load_from_string(STYLE_CSS);
        gtk::style_context_add_provider_for_display(
            disp,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_USER + 1,
        );
        std::mem::forget(provider);
        if let Some(glass_style) = glass::install(
            disp,
            glass::find_settings("ringo-tour"),
            GLASS_SELECTORS,
            GLASS_LIGHT_RGB,
            GLASS_DARK_RGB,
            gtk::STYLE_PROVIDER_PRIORITY_USER + 2,
        ) {
            std::mem::forget(glass_style);
        }
    }
    Ok(())
}

fn make_feature_card(card: &FeatureCard) -> gtk::Box {
    let bx = app_common::make_box(true, 6, "tour-card");
    bx.set_hexpand(true);
    let head = app_common::make_box(false, 8, "");
    let icon = gtk::Image::from_icon_name(card.icon);
    icon.set_pixel_size(18);
    head.append(&icon);
    head.append(&app_common::make_label(
        card.title,
        "tour-card-title",
        true,
        false,
        false,
    ));
    bx.append(&head);
    bx.append(&app_common::make_label(
        card.body,
        "tour-card-body",
        true,
        false,
        false,
    ));
    bx
}

fn make_two_col_grid(cards: &[FeatureCard]) -> gtk::Grid {
    let grid = gtk::Grid::new();
    grid.set_column_homogeneous(true);
    grid.set_column_spacing(12);
    grid.set_row_spacing(12);
    for (idx, card) in cards.iter().enumerate() {
        let col = (idx % 2) as i32;
        let row = (idx / 2) as i32;
        grid.attach(&make_feature_card(card), col, row, 1, 1);
    }
    grid
}

fn make_shortcut_quickref_card() -> gtk::Box {
    let card = app_common::make_box(true, 8, "tour-card");
    card.append(&app_common::make_label(
        "主要キーボードショートカット早見表（Super + K で全項目を検索できます）",
        "tour-card-title",
        true,
        false,
        false,
    ));

    let grid = gtk::Grid::new();
    grid.set_column_homogeneous(true);
    grid.set_column_spacing(10);
    grid.set_row_spacing(6);
    for (idx, item) in DESKTOP_SHORTCUTS.iter().enumerate() {
        let cell = app_common::make_box(false, 8, "tour-shortcut-cell");
        let kbd = gtk::Label::new(Some(item.keys));
        kbd.add_css_class("tour-kbd");
        kbd.set_valign(gtk::Align::Center);
        cell.append(&kbd);

        let act = app_common::make_label(item.action, "tour-card-body", true, false, false);
        act.set_hexpand(true);
        act.set_valign(gtk::Align::Center);
        cell.append(&act);

        grid.attach(&cell, (idx % 2) as i32, (idx / 2) as i32, 1, 1);
    }
    card.append(&grid);
    card
}

fn make_code_block(text: &str) -> gtk::Box {
    let frame = app_common::make_box(true, 0, "tour-code-frame");
    let tv = gtk::TextView::new();
    tv.set_editable(false);
    tv.set_cursor_visible(true);
    tv.set_wrap_mode(gtk::WrapMode::WordChar);
    tv.set_monospace(true);
    tv.add_css_class("tour-code-view");
    tv.buffer().set_text(text);
    frame.append(&tv);
    frame
}

fn make_prompt_card(ex: &PromptExample) -> gtk::Box {
    let card = app_common::make_box(true, 8, "tour-card");
    let top = app_common::make_box(false, 8, "");

    let badge = gtk::Label::new(Some(ex.badge));
    badge.add_css_class("tour-badge");
    badge.set_valign(gtk::Align::Center);
    top.append(&badge);

    let title_box = app_common::make_box(true, 2, "");
    title_box.set_hexpand(true);
    title_box.append(&app_common::make_label(
        ex.title,
        "tour-card-title",
        true,
        false,
        false,
    ));
    title_box.append(&app_common::make_label(
        ex.subtitle,
        "tour-card-body",
        true,
        false,
        false,
    ));
    top.append(&title_box);

    let copied_lbl = gtk::Label::new(Some("コピーしました"));
    copied_lbl.add_css_class("tour-copied-pill");
    copied_lbl.set_visible(false);
    copied_lbl.set_valign(gtk::Align::Center);
    top.append(&copied_lbl);

    let copy_btn = gtk::Button::with_label("プロンプトをコピー");
    copy_btn.add_css_class("suggested-action");
    copy_btn.set_valign(gtk::Align::Center);
    let prompt_str = ex.prompt;
    let copied_ref = copied_lbl.clone();
    copy_btn.connect_clicked(move |_| {
        copy_to_clipboard(prompt_str);
        copied_ref.set_visible(true);
    });
    top.append(&copy_btn);

    card.append(&top);
    card.append(&make_code_block(ex.prompt));
    card
}

fn make_manual_card(mc: &ManualCard) -> gtk::Box {
    let card = app_common::make_box(true, 8, "tour-card");
    let top = app_common::make_box(false, 8, "");

    let title = app_common::make_label(mc.title, "tour-card-title", true, false, false);
    title.set_hexpand(true);
    top.append(&title);

    let copied_lbl = gtk::Label::new(Some("コピーしました"));
    copied_lbl.add_css_class("tour-copied-pill");
    copied_lbl.set_visible(false);
    copied_lbl.set_valign(gtk::Align::Center);
    top.append(&copied_lbl);

    let copy_btn = gtk::Button::with_label("コマンドをコピー");
    copy_btn.set_valign(gtk::Align::Center);
    let cmd_str = mc.commands;
    let copied_ref = copied_lbl.clone();
    copy_btn.connect_clicked(move |_| {
        copy_to_clipboard(cmd_str);
        copied_ref.set_visible(true);
    });
    top.append(&copy_btn);

    card.append(&top);
    card.append(&app_common::make_label(
        mc.explanation,
        "tour-card-body",
        true,
        false,
        false,
    ));
    card.append(&make_code_block(mc.commands));
    card
}

fn open_screenshot_lightbox(
    parent: &adw::ApplicationWindow,
    title: &str,
    caption: &str,
    texture: &gtk::gdk::Texture,
) {
    let dlg = adw::Dialog::builder()
        .title(title)
        .content_width(980)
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

    let frame = app_common::make_box(true, 0, "tour-screenshot-frame");
    frame.set_vexpand(true);
    frame.set_hexpand(true);

    let pic = gtk::Picture::for_paintable(texture);
    pic.set_content_fit(gtk::ContentFit::Contain);
    pic.set_can_shrink(true);
    pic.set_hexpand(true);
    pic.set_vexpand(true);
    frame.append(&pic);
    body.append(&frame);

    let cap_lbl = app_common::make_label(caption, "tour-screenshot-caption", true, false, false);
    cap_lbl.set_halign(gtk::Align::Center);
    body.append(&cap_lbl);

    tv.set_content(Some(&body));
    dlg.set_child(Some(&tv));
    dlg.present(Some(parent));
}

struct LoadedScreenshot {
    spec: &'static ScreenshotSpec,
    texture: gtk::gdk::Texture,
}

fn load_slide_screenshots(
    specs: &'static [ScreenshotSpec],
    assets_dir: Option<&Path>,
) -> Vec<LoadedScreenshot> {
    let Some(dir) = assets_dir else {
        return Vec::new();
    };
    let mut loaded = Vec::with_capacity(specs.len());
    for spec in specs {
        let path = dir.join(spec.filename);
        let file = gtk::gio::File::for_path(&path);
        match gtk::gdk::Texture::from_file(&file) {
            Ok(texture) => loaded.push(LoadedScreenshot { spec, texture }),
            Err(_) => return Vec::new(),
        }
    }
    loaded
}

fn build_screenshot_gallery(
    win: &adw::ApplicationWindow,
    meta: &SlideHeader,
    assets_dir: Option<&Path>,
) -> gtk::Widget {
    if meta.screenshots.is_empty() {
        return build_hero_canvas(meta.scene).upcast();
    }
    let items = load_slide_screenshots(meta.screenshots, assets_dir);
    if items.is_empty() {
        return build_hero_canvas(meta.scene).upcast();
    }

    let items_rc = Rc::new(items);
    let selected_idx = Rc::new(Cell::new(0usize));

    let card = app_common::make_box(true, 8, "tour-screenshot-card");

    // Top row: screenshot title (or gallery tabs when >1) + Expand button
    let top_row = app_common::make_box(false, 8, "");
    let title_lbl = app_common::make_label(
        items_rc[0].spec.title,
        "tour-card-title",
        true,
        false,
        false,
    );
    title_lbl.set_hexpand(true);
    title_lbl.set_valign(gtk::Align::Center);

    let mut tab_buttons: Vec<gtk::Button> = Vec::new();
    if items_rc.len() > 1 {
        let tabs_box = app_common::make_box(false, 6, "");
        tabs_box.set_hexpand(true);
        tabs_box.set_valign(gtk::Align::Center);
        for (i, item) in items_rc.iter().enumerate() {
            let b = gtk::Button::with_label(item.spec.tab_label);
            b.add_css_class("tour-gallery-tab");
            if i == 0 {
                b.add_css_class("is-active");
            }
            tabs_box.append(&b);
            tab_buttons.push(b);
        }
        top_row.append(&tabs_box);
    } else {
        top_row.append(&title_lbl);
    }

    let zoom_btn = gtk::Button::new();
    let zoom_inner = app_common::make_box(false, 4, "");
    let zoom_icon = gtk::Image::from_icon_name("view-fullscreen-symbolic");
    zoom_icon.set_pixel_size(14);
    zoom_inner.append(&zoom_icon);
    zoom_inner.append(&gtk::Label::new(Some("拡大表示")));
    zoom_btn.set_child(Some(&zoom_inner));
    zoom_btn.set_valign(gtk::Align::Center);
    zoom_btn.set_tooltip_text(Some("スクリーンショットを大きいサイズで表示"));
    top_row.append(&zoom_btn);
    card.append(&top_row);

    if items_rc.len() > 1 {
        card.append(&title_lbl);
    }

    // Main screenshot preview
    let frame = app_common::make_box(true, 0, "tour-screenshot-frame");
    frame.set_halign(gtk::Align::Center);
    let picture = gtk::Picture::for_paintable(&items_rc[0].texture);
    picture.set_content_fit(gtk::ContentFit::Contain);
    picture.set_can_shrink(true);
    picture.set_hexpand(false);
    picture.set_size_request(560, 315);
    frame.append(&picture);
    card.append(&frame);

    let caption_lbl = app_common::make_label(
        items_rc[0].spec.caption,
        "tour-screenshot-caption",
        true,
        false,
        false,
    );
    card.append(&caption_lbl);

    let tab_buttons_rc = Rc::new(tab_buttons);
    for (i, btn) in tab_buttons_rc.iter().enumerate() {
        let items_c = Rc::clone(&items_rc);
        let tabs_c = Rc::clone(&tab_buttons_rc);
        let sel_c = Rc::clone(&selected_idx);
        let pic_c = picture.clone();
        let ttl_c = title_lbl.clone();
        let cap_c = caption_lbl.clone();
        btn.connect_clicked(move |_| {
            sel_c.set(i);
            for (j, tb) in tabs_c.iter().enumerate() {
                if j == i {
                    tb.add_css_class("is-active");
                } else {
                    tb.remove_css_class("is-active");
                }
            }
            let item = &items_c[i];
            pic_c.set_paintable(Some(&item.texture));
            ttl_c.set_label(item.spec.title);
            cap_c.set_label(item.spec.caption);
        });
    }

    // Lightbox trigger from button and image click
    {
        let items_c = Rc::clone(&items_rc);
        let sel_c = Rc::clone(&selected_idx);
        let w = win.clone();
        zoom_btn.connect_clicked(move |_| {
            let item = &items_c[sel_c.get()];
            open_screenshot_lightbox(&w, item.spec.title, item.spec.caption, &item.texture);
        });
    }
    {
        let click = gtk::GestureClick::new();
        let items_c = Rc::clone(&items_rc);
        let sel_c = Rc::clone(&selected_idx);
        let w = win.clone();
        click.connect_released(move |_, _, _, _| {
            let item = &items_c[sel_c.get()];
            open_screenshot_lightbox(&w, item.spec.title, item.spec.caption, &item.texture);
        });
        frame.add_controller(click);
    }

    card.upcast()
}

fn make_slide_shell(
    win: &adw::ApplicationWindow,
    index: usize,
    assets_dir: Option<&Path>,
) -> (gtk::ScrolledWindow, gtk::Box) {
    let meta = &SLIDES[index];
    let inner = app_common::make_box(true, 10, "");
    inner.set_margin_start(24);
    inner.set_margin_end(24);
    inner.set_margin_top(10);
    inner.set_margin_bottom(14);

    // Header text
    let head = app_common::make_box(true, 4, "");
    head.append(&app_common::make_label(
        meta.step_label,
        "tour-step-kicker",
        false,
        false,
        false,
    ));
    head.append(&app_common::make_label(
        meta.title,
        "tour-slide-title",
        true,
        false,
        false,
    ));
    head.append(&app_common::make_label(
        meta.lead,
        "tour-slide-lead",
        true,
        false,
        false,
    ));
    inner.append(&head);

    // Screenshot gallery (or Cairo fallback when assets are absent)
    inner.append(&build_screenshot_gallery(win, meta, assets_dir));

    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vscrollbar_policy(gtk::PolicyType::Automatic)
        .hexpand(true)
        .vexpand(true)
        .child(&inner)
        .build();
    (scroller, inner)
}

fn build_agent_launcher_row(win: &adw::ApplicationWindow) -> gtk::Box {
    let row = app_common::make_box(false, 8, "");
    row.set_halign(gtk::Align::Start);

    let agents: &[(&str, &str, &str, &[&str], Option<&str>)] = &[
        ("Claude を開く", CLAUDE_BIN, "claude-desktop", &[], None),
        ("Codex (アプリ) を開く", CODEX_BIN, "chatgpt", &[], None),
        (
            "Antigravity を開く",
            ANTIGRAVITY_BIN,
            "antigravity",
            &["/etc/nixos"],
            None,
        ),
        (
            "端末を /etc/nixos で開く",
            TERMINAL_BIN,
            "ringo-terminal",
            &[],
            Some("/etc/nixos"),
        ),
    ];
    for &(label, pref, fb, args, wd) in agents {
        let btn = gtk::Button::with_label(label);
        let w = win.clone();
        btn.connect_clicked(move |_| spawn_detached(&w, label, pref, fb, args, wd));
        row.append(&btn);
    }
    row
}

fn build_all_slides(win: &adw::ApplicationWindow) -> Vec<gtk::Widget> {
    let assets_dir = resolve_assets_dir();
    let assets_ref = assets_dir.as_deref();
    let mut pages = Vec::with_capacity(SLIDES.len());

    // Slide 0: Welcome & Features
    {
        let (scroll, body) = make_slide_shell(win, 0, assets_ref);
        body.append(&make_two_col_grid(RINGO_FEATURES));
        pages.push(scroll.upcast());
    }

    // Slide 1: Desktop Usage Guide
    {
        let (scroll, body) = make_slide_shell(win, 1, assets_ref);
        body.append(&make_two_col_grid(DESKTOP_USAGE_CARDS));
        body.append(&make_shortcut_quickref_card());

        let actions = app_common::make_box(false, 8, "");
        let open_app = gtk::Button::with_label("外観・テーマを開く");
        open_app.add_css_class("suggested-action");
        let w1 = win.clone();
        open_app.connect_clicked(move |_| {
            spawn_detached(
                &w1,
                "外観設定",
                SETTINGS_BIN,
                "nixos-system-settings",
                &["--panel", "appearance"],
                None,
            );
        });
        actions.append(&open_app);

        let open_dock = gtk::Button::with_label("デスクトップと Dock");
        let w2 = win.clone();
        open_dock.connect_clicked(move |_| {
            spawn_detached(
                &w2,
                "デスクトップと Dock",
                SETTINGS_BIN,
                "nixos-system-settings",
                &["--panel", "desktop"],
                None,
            );
        });
        actions.append(&open_dock);

        let open_disp = gtk::Button::with_label("画面配置（最大 4 台対応）");
        let w3 = win.clone();
        open_disp.connect_clicked(move |_| {
            spawn_detached(
                &w3,
                "画面配置設定",
                SETTINGS_BIN,
                "nixos-system-settings",
                &["--panel", "display"],
                None,
            );
        });
        actions.append(&open_disp);

        body.append(&actions);
        pages.push(scroll.upcast());
    }

    // Slide 2: How to Install Applications Declaratively
    {
        let (scroll, body) = make_slide_shell(win, 2, assets_ref);

        let warn = app_common::make_box(true, 4, "tour-callout-warn");
        warn.append(&app_common::make_label(
            "注意：命令的コマンド（nix-env -i や素の flatpak install）は使わないでください",
            "tour-callout-warn-title",
            true,
            false,
            false,
        ));
        warn.append(&app_common::make_label(
            "NixOS 再構築時に設定と食い違いが起きたり消えたりします。必ず以下の 3 つの宣言的方法のいずれかをお使いください。",
            "tour-card-body",
            true,
            false,
            false,
        ));
        body.append(&warn);

        // Method 1: GUI Ringo Software
        let gui_card = app_common::make_box(true, 8, "tour-card");
        let gui_top = app_common::make_box(false, 8, "");
        let gui_badge = gtk::Label::new(Some("方法 1（GUI・最も手軽）"));
        gui_badge.add_css_class("tour-badge");
        gui_badge.set_valign(gtk::Align::Center);
        gui_top.append(&gui_badge);
        let gui_title = app_common::make_label(
            "「Ringo ソフトウェア」ストアからワンクリック導入",
            "tour-card-title",
            true,
            false,
            false,
        );
        gui_title.set_hexpand(true);
        gui_title.set_valign(gtk::Align::Center);
        gui_top.append(&gui_title);
        let sw_btn = gtk::Button::with_label("Ringo ソフトウェアを開く");
        sw_btn.add_css_class("suggested-action");
        let w_sw = win.clone();
        sw_btn.connect_clicked(move |_| {
            spawn_detached(&w_sw, "Ringo ソフトウェア", SOFTWARE_BIN, "ringo-software", &[], None);
        });
        gui_top.append(&sw_btn);
        gui_card.append(&gui_top);
        gui_card.append(&app_common::make_label(
            "1. Spotlight (Super+Space) またはアプリ一覧から「ソフトウェア」を開き、初回は「カタログを取得」をクリックします。\n\
2. Firefox・Slack・Discord・Obsidian・Blender などを検索して「入手」をクリックし、管理者パスワードを入力します。\n\
3. 内部で `/etc/nixos/flatpak-apps.json` へ自動宣言追記 → `nix build` → `nixos-rebuild switch` まで自動完了します（中止・失敗時は自動ロールバック）。",
            "tour-card-body",
            true,
            false,
            false,
        ));
        body.append(&gui_card);

        // Method 2: AI Agent (CLI / system integration / SP mode)
        body.append(&make_prompt_card(&INSTALL_APP_PROMPT));

        let sp_bar = app_common::make_box(false, 8, "");
        let open_sp = gtk::Button::with_label("Ringo SPモード（拡張機能一括導入）を開く");
        let w_sp = win.clone();
        open_sp.connect_clicked(move |_| {
            spawn_detached(
                &w_sp,
                "Ringo SPモード",
                SETTINGS_BIN,
                "nixos-system-settings",
                &["--panel", "system"],
                None,
            );
        });
        sp_bar.append(&open_sp);
        body.append(&sp_bar);

        // Method 3: Manual editing
        body.append(&make_manual_card(&MANUAL_INSTALL_CARD));

        pages.push(scroll.upcast());
    }

    // Slide 3: First-Boot Recommendation — Software Update
    {
        let (scroll, body) = make_slide_shell(win, 3, assets_ref);

        let callout = app_common::make_box(true, 4, "tour-callout-ok");
        callout.append(&app_common::make_label(
            "初回起動時の最優先おすすめ操作：システムアップデート（推奨）の実行",
            "tour-callout-ok-title",
            true,
            false,
            false,
        ));
        callout.append(&app_common::make_label(
            "OS 本体・専用カーネル・Ringo 自作アプリ・Flatpak アプリを検証済み stable チャネルの最新状態へまとめて更新すると、以降の作業がもっとも安定します。",
            "tour-card-body",
            true,
            false,
            false,
        ));
        body.append(&callout);

        for step in FIRST_BOOT_STEPS {
            body.append(&make_feature_card(step));
        }

        let actions = app_common::make_box(false, 10, "");
        let upd_btn = gtk::Button::with_label("ソフトウェアアップデートを開く");
        upd_btn.add_css_class("suggested-action");
        let w1 = win.clone();
        upd_btn.connect_clicked(move |_| {
            spawn_detached(
                &w1,
                "ソフトウェアアップデート",
                SETTINGS_BIN,
                "nixos-system-settings",
                &["--panel", "software-update"],
                None,
            );
        });
        actions.append(&upd_btn);

        let wifi_btn = gtk::Button::with_label("Wi-Fi / ネットワーク設定を開く");
        let w2 = win.clone();
        wifi_btn.connect_clicked(move |_| {
            spawn_detached(
                &w2,
                "Wi-Fi 設定",
                SETTINGS_BIN,
                "nixos-system-settings",
                &["--panel", "wifi"],
                None,
            );
        });
        actions.append(&wifi_btn);
        body.append(&actions);

        pages.push(scroll.upcast());
    }

    // Slide 4: Daily Maintenance & Ringo SP Mode (AI Agent Recommended)
    {
        let (scroll, body) = make_slide_shell(win, 4, assets_ref);

        let callout = app_common::make_box(true, 4, "tour-callout-ok");
        callout.append(&app_common::make_label(
            "推奨：日常の保守作業・トラブル解決・SPモード拡張は AI エージェントへ",
            "tour-callout-ok-title",
            true,
            false,
            false,
        ));
        callout.append(&app_common::make_label(
            "Claude Code・Codex・Antigravity は /etc/nixos の薄いホスト構成を理解し、現状診断・宣言ファイル編集・事前ビルド検証・反映コマンド案内まで安全に行ってくれます。",
            "tour-card-body",
            true,
            false,
            false,
        ));
        body.append(&callout);

        for ex in AI_PROMPT_EXAMPLES {
            body.append(&make_prompt_card(ex));
        }

        let launch_card = app_common::make_box(true, 8, "tour-card");
        launch_card.append(&app_common::make_label(
            "コピーしたプロンプトの貼り付け先 & 関連ツール",
            "tour-card-title",
            true,
            false,
            false,
        ));
        launch_card.append(&app_common::make_label(
            "下のアプリまたは /etc/nixos で開いた端末（`claude` / `codex` / `agy`）に貼り付けて送信してください。",
            "tour-card-body",
            true,
            false,
            false,
        ));
        launch_card.append(&build_agent_launcher_row(win));

        let tools_row = app_common::make_box(false, 8, "");
        let b_sp = gtk::Button::with_label("Ringo SPモードを開く");
        let w_sp = win.clone();
        b_sp.connect_clicked(move |_| {
            spawn_detached(
                &w_sp,
                "Ringo SPモード",
                SETTINGS_BIN,
                "nixos-system-settings",
                &["--panel", "system"],
                None,
            );
        });
        tools_row.append(&b_sp);

        let b_mgr = gtk::Button::with_label("システム管理を開く");
        let w_mgr = win.clone();
        b_mgr.connect_clicked(move |_| {
            spawn_detached(&w_mgr, "システム管理", MANAGER_BIN, "system-manager", &[], None);
        });
        tools_row.append(&b_mgr);
        launch_card.append(&tools_row);

        body.append(&launch_card);
        pages.push(scroll.upcast());
    }

    // Slide 5: Manual Maintenance Guide (Advanced)
    {
        let (scroll, body) = make_slide_shell(win, 5, assets_ref);

        let warn = app_common::make_box(true, 4, "tour-callout-warn");
        warn.append(&app_common::make_label(
            "⚠ 手動保守は上級者向けです（通常は前ページの AI エージェントをご利用ください）",
            "tour-callout-warn-title",
            true,
            false,
            false,
        ));
        warn.append(&app_common::make_label(
            "NixOS では構文ミス・重複宣言・Git 管理時の `git add -N` 漏れ・命令的コマンドによる不整合で更新に失敗する落とし穴があります。以下は手動で保守・復旧したい場合のリファレンスです。",
            "tour-card-body",
            true,
            false,
            false,
        ));
        body.append(&warn);

        for mc in MANUAL_MAINTENANCE_CARDS {
            body.append(&make_manual_card(mc));
        }

        pages.push(scroll.upcast());
    }

    // Slide 6: Ready to Start + Quick Actions
    {
        let (scroll, body) = make_slide_shell(win, 6, assets_ref);

        let checklist = app_common::make_box(true, 8, "tour-card");
        checklist.append(&app_common::make_label(
            "初回スタートのおすすめアクション",
            "tour-card-title",
            true,
            false,
            false,
        ));
        checklist.append(&app_common::make_label(
            "• まず「ソフトウェアアップデート」から「システムを更新」を実行して最新化\n\
• 毎日の操作は Super（2D 全体ビュー）・Super+Space（Spotlight）・Super+K（ショートカット一覧）を活用\n\
• アプリ追加は GUI「Ringo ソフトウェア」または標準搭載 AI エージェント（Claude / Codex / Antigravity）へ依頼\n\
• ハードウェア最適化や開発・仮想化・ゲーム拡張は「システム設定 → システム → Ringo SPモード」の専用プロンプトを活用\n\
• このツアーガイドは、いつでも Spotlight やアプリ一覧の「Ringo ツアーガイド」から開き直せます",
            "tour-card-body",
            true,
            false,
            false,
        ));
        body.append(&checklist);

        let quick_card = app_common::make_box(true, 10, "tour-card");
        quick_card.append(&app_common::make_label(
            "クイックランチャー",
            "tour-card-title",
            true,
            false,
            false,
        ));

        let row1 = app_common::make_box(false, 8, "");
        let b_upd = gtk::Button::with_label("ソフトウェアアップデート");
        b_upd.add_css_class("suggested-action");
        let w1 = win.clone();
        b_upd.connect_clicked(move |_| {
            spawn_detached(
                &w1,
                "ソフトウェアアップデート",
                SETTINGS_BIN,
                "nixos-system-settings",
                &["--panel", "software-update"],
                None,
            );
        });
        row1.append(&b_upd);

        let b_sw = gtk::Button::with_label("Ringo ソフトウェア");
        let w2 = win.clone();
        b_sw.connect_clicked(move |_| {
            spawn_detached(&w2, "Ringo ソフトウェア", SOFTWARE_BIN, "ringo-software", &[], None);
        });
        row1.append(&b_sw);

        let b_sp = gtk::Button::with_label("Ringo SPモード");
        let w3 = win.clone();
        b_sp.connect_clicked(move |_| {
            spawn_detached(
                &w3,
                "Ringo SPモード",
                SETTINGS_BIN,
                "nixos-system-settings",
                &["--panel", "system"],
                None,
            );
        });
        row1.append(&b_sp);

        let b_app = gtk::Button::with_label("外観をカスタマイズ");
        let w4 = win.clone();
        b_app.connect_clicked(move |_| {
            spawn_detached(
                &w4,
                "外観設定",
                SETTINGS_BIN,
                "nixos-system-settings",
                &["--panel", "appearance"],
                None,
            );
        });
        row1.append(&b_app);

        let b_mgr = gtk::Button::with_label("システム管理");
        let w5 = win.clone();
        b_mgr.connect_clicked(move |_| {
            spawn_detached(&w5, "システム管理", MANAGER_BIN, "system-manager", &[], None);
        });
        row1.append(&b_mgr);

        quick_card.append(&row1);
        quick_card.append(&build_agent_launcher_row(win));
        body.append(&quick_card);

        pages.push(scroll.upcast());
    }

    pages
}

struct TourUi {
    window: adw::ApplicationWindow,
    carousel: adw::Carousel,
    pages: Vec<gtk::Widget>,
}

fn build_window(app: &adw::Application, opts: LaunchOptions) -> TourUi {
    let _ = install_style(gtk::gdk::Display::default().as_ref());

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Ringo ツアーガイド")
        .default_width(980)
        .default_height(740)
        .build();
    window.add_css_class("ringo-tour-window");

    let root = app_common::make_box(true, 0, "");

    // Header bar with quick step-tab navigation
    let header = adw::HeaderBar::new();
    header.add_css_class("tour-header");
    let tabs_box = app_common::make_box(false, 4, "");
    tabs_box.set_halign(gtk::Align::Center);
    let mut tab_buttons: Vec<gtk::Button> = Vec::with_capacity(SLIDES.len());
    for (idx, meta) in SLIDES.iter().enumerate() {
        let btn = gtk::Button::with_label(&format!("{}. {}", idx + 1, meta.nav_short));
        btn.add_css_class("tour-step-tab");
        if idx == opts.initial_slide {
            btn.add_css_class("is-current");
        }
        tabs_box.append(&btn);
        tab_buttons.push(btn);
    }
    header.set_title_widget(Some(&tabs_box));
    root.append(&header);

    // Carousel of all 7 graphical slides
    let carousel = adw::Carousel::new();
    carousel.set_hexpand(true);
    carousel.set_vexpand(true);
    carousel.set_allow_mouse_drag(false);
    carousel.set_allow_scroll_wheel(false);
    let pages = build_all_slides(&window);
    for page in &pages {
        carousel.append(page);
    }
    root.append(&carousel);

    // Footer bar: auto-show checkbox + dots + Prev / Next-Finish buttons
    let footer = app_common::make_box(false, 12, "tour-footer");

    let dont_show_again = gtk::CheckButton::with_label("次回起動時は自動で表示しない");
    dont_show_again.set_active(true);
    dont_show_again.set_visible(opts.first_boot || !is_tour_completed());
    footer.append(&dont_show_again);

    let center_box = app_common::make_box(false, 16, "");
    center_box.set_hexpand(true);
    center_box.set_halign(gtk::Align::Center);
    let dots = adw::CarouselIndicatorDots::new();
    dots.set_carousel(Some(&carousel));
    center_box.append(&dots);
    let counter_lbl = gtk::Label::new(Some(&format!(
        "{} / {}",
        opts.initial_slide + 1,
        SLIDES.len()
    )));
    counter_lbl.add_css_class("tour-page-counter");
    counter_lbl.set_margin_start(12);
    center_box.append(&counter_lbl);
    footer.append(&center_box);

    let nav_box = app_common::make_box(false, 8, "");
    let prev_btn = gtk::Button::with_label("戻る");
    prev_btn.set_sensitive(opts.initial_slide > 0);
    let next_btn = gtk::Button::with_label("次へ");
    next_btn.add_css_class("suggested-action");
    nav_box.append(&prev_btn);
    nav_box.append(&next_btn);
    footer.append(&nav_box);
    root.append(&footer);

    window.set_content(Some(&root));

    let total = SLIDES.len();
    let initial = opts.initial_slide.min(total.saturating_sub(1));
    let current_idx = Rc::new(Cell::new(initial));
    let pages_rc = Rc::new(pages.clone());
    let tabs_rc = Rc::new(tab_buttons);

    let sync_ui: Rc<dyn Fn(usize)> = {
        let tabs = Rc::clone(&tabs_rc);
        let prev = prev_btn.clone();
        let next = next_btn.clone();
        let counter = counter_lbl.clone();
        Rc::new(move |idx: usize| {
            for (i, btn) in tabs.iter().enumerate() {
                if i == idx {
                    btn.add_css_class("is-current");
                } else {
                    btn.remove_css_class("is-current");
                }
            }
            prev.set_sensitive(idx > 0);
            if idx + 1 >= total {
                next.set_label("ツアーを完了してはじめる");
            } else {
                next.set_label("次へ");
            }
            counter.set_label(&format!("{} / {total}", idx + 1));
        })
    };

    if initial > 0 && initial < pages_rc.len() {
        carousel.scroll_to(&pages_rc[initial], false);
    }
    sync_ui(initial);

    let go_to: Rc<dyn Fn(usize)> = {
        let car = carousel.clone();
        let pgs = Rc::clone(&pages_rc);
        let cur = Rc::clone(&current_idx);
        let sync = Rc::clone(&sync_ui);
        Rc::new(move |idx: usize| {
            let clamped = idx.min(pgs.len().saturating_sub(1));
            cur.set(clamped);
            car.scroll_to(&pgs[clamped], true);
            sync(clamped);
        })
    };

    for (i, btn) in tabs_rc.iter().enumerate() {
        let go = Rc::clone(&go_to);
        btn.connect_clicked(move |_| go(i));
    }

    {
        let cur = Rc::clone(&current_idx);
        let sync = Rc::clone(&sync_ui);
        carousel.connect_page_changed(move |_c, page_idx| {
            let idx = (page_idx as usize).min(total.saturating_sub(1));
            cur.set(idx);
            sync(idx);
        });
    }

    {
        let cur = Rc::clone(&current_idx);
        let go = Rc::clone(&go_to);
        prev_btn.connect_clicked(move |_| {
            let idx = cur.get();
            if idx > 0 {
                go(idx - 1);
            }
        });
    }

    let persist_completion: Rc<dyn Fn()> = {
        let chk = dont_show_again.clone();
        let smoke = opts.smoke_test;
        let first_boot = opts.first_boot;
        Rc::new(move || {
            if smoke {
                return;
            }
            if chk.is_active() {
                mark_tour_completed();
            } else if first_boot {
                clear_tour_completed();
            }
        })
    };

    {
        let cur = Rc::clone(&current_idx);
        let go = Rc::clone(&go_to);
        let win_close = window.clone();
        let persist = Rc::clone(&persist_completion);
        next_btn.connect_clicked(move |_| {
            let idx = cur.get();
            if idx + 1 < total {
                go(idx + 1);
            } else {
                persist();
                win_close.close();
            }
        });
    }

    {
        let persist = Rc::clone(&persist_completion);
        window.connect_close_request(move |_| {
            persist();
            glib::Propagation::Proceed
        });
    }

    // Keyboard shortcuts: Left / Right arrow for slide navigation, Escape to close
    let key_ctrl = gtk::EventControllerKey::new();
    {
        let cur = Rc::clone(&current_idx);
        let go = Rc::clone(&go_to);
        let win_esc = window.clone();
        key_ctrl.connect_key_pressed(move |_, key, _, _| match key {
            gtk::gdk::Key::Left => {
                let i = cur.get();
                if i > 0 {
                    go(i - 1);
                }
                glib::Propagation::Stop
            }
            gtk::gdk::Key::Right => {
                let i = cur.get();
                if i + 1 < total {
                    go(i + 1);
                }
                glib::Propagation::Stop
            }
            gtk::gdk::Key::Escape => {
                win_esc.close();
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        });
    }
    window.add_controller(key_ctrl);

    // Repaint Cairo canvases when dark/light mode changes dynamically
    {
        let pgs = Rc::clone(&pages_rc);
        let style_mgr = adw::StyleManager::default();
        let _guard = RefCell::new(style_mgr.connect_dark_notify(move |_| {
            for p in pgs.iter() {
                p.queue_draw();
            }
        }));
        std::mem::forget(_guard);
    }

    TourUi {
        window,
        carousel,
        pages,
    }
}

fn validate_tour_content() -> Result<(), String> {
    if SLIDES.len() != 7 {
        return Err(format!("expected 7 slides, got {}", SLIDES.len()));
    }
    if RINGO_FEATURES.len() < 4
        || DESKTOP_USAGE_CARDS.len() < 4
        || DESKTOP_SHORTCUTS.len() < 8
        || FIRST_BOOT_STEPS.len() < 3
        || AI_PROMPT_EXAMPLES.len() < 3
        || MANUAL_MAINTENANCE_CARDS.len() < 3
    {
        return Err("missing expected tour feature/usage/shortcut/manual cards".to_string());
    }

    let mut seen_shots: HashSet<&str> = HashSet::new();
    for (idx, slide) in SLIDES.iter().enumerate() {
        if slide.scene != HeroScene::ManualMaintenance && slide.screenshots.is_empty() {
            return Err(format!("slide {idx} missing screenshots"));
        }
        for s in slide.screenshots {
            if !seen_shots.insert(s.filename) {
                return Err(format!("duplicate screenshot filename {}", s.filename));
            }
        }
    }
    if seen_shots.len() != 11 {
        return Err(format!("expected 11 unique tour screenshots, got {}", seen_shots.len()));
    }

    let usage_joined = format!(
        "{}\n{}",
        DESKTOP_USAGE_CARDS
            .iter()
            .map(|c| format!("{}\n{}", c.title, c.body))
            .collect::<Vec<_>>()
            .join("\n"),
        DESKTOP_SHORTCUTS
            .iter()
            .map(|s| format!("{}\n{}", s.keys, s.action))
            .collect::<Vec<_>>()
            .join("\n")
    );
    for required in ["Super", "Super + K", "ホイール"] {
        if !usage_joined.contains(required) {
            return Err(format!("desktop usage guide missing '{required}'"));
        }
    }

    let install_joined = format!(
        "{}\n{}\n{}",
        INSTALL_APP_PROMPT.prompt, MANUAL_INSTALL_CARD.explanation, MANUAL_INSTALL_CARD.commands
    );
    for required in ["local.nix", "flatpak-apps.json", "nixos-rebuild switch"] {
        if !install_joined.contains(required) {
            return Err(format!("app installation guide missing '{required}'"));
        }
    }
    if !SLIDES[2]
        .screenshots
        .iter()
        .any(|s| s.title.contains("Ringo ソフトウェア"))
    {
        return Err("install apps slide missing Ringo ソフトウェア screenshot".to_string());
    }

    let has_daily = AI_PROMPT_EXAMPLES
        .iter()
        .any(|p| p.prompt.contains("保守") && p.prompt.contains("nix-collect-garbage"));
    let has_install = INSTALL_APP_PROMPT.prompt.contains("local.nix")
        && INSTALL_APP_PROMPT.prompt.contains("flatpak-apps.json");
    if !has_daily || !has_install {
        return Err("AI prompt examples must cover daily maintenance and app installation".to_string());
    }

    let manual_joined: String = MANUAL_MAINTENANCE_CARDS
        .iter()
        .map(|m| format!("{}\n{}", m.explanation, m.commands))
        .collect::<Vec<_>>()
        .join("\n");
    for required in [
        "nix flake check",
        "nixos-rebuild switch",
        "--rollback",
        "git -C /etc/nixos add -N",
        "nix-collect-garbage",
        "local.nix",
        "flatpak-apps.json",
    ] {
        if !manual_joined.contains(required) {
            return Err(format!("manual maintenance guide missing '{required}'"));
        }
    }
    Ok(())
}

fn run_self_check() -> Result<(), String> {
    validate_tour_content()?;
    let assets_dir = resolve_assets_dir();
    if std::env::var_os(ASSETS_DIR_ENV)
        .filter(|v| !v.is_empty())
        .is_some()
        && assets_dir.is_none()
    {
        return Err(format!("{ASSETS_DIR_ENV} does not point to an existing directory"));
    }

    if gtk::init().is_ok() {
        let _ = adw::init();
        app_common::validate_css(STYLE_CSS)
            .map_err(|errs| format!("CSS error: {}", errs.join("; ")))?;

        if let Some(dir) = assets_dir.as_deref() {
            for slide in SLIDES {
                for spec in slide.screenshots {
                    let p = dir.join(spec.filename);
                    if !p.is_file() {
                        return Err(format!("missing screenshot asset: {}", p.display()));
                    }
                    let file = gtk::gio::File::for_path(&p);
                    gtk::gdk::Texture::from_file(&file).map_err(|e| {
                        format!("failed to decode screenshot {}: {e}", p.display())
                    })?;
                }
            }
        }

        let app = adw::Application::builder()
            .application_id(APP_ID)
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        let ui = build_window(
            &app,
            LaunchOptions {
                first_boot: true,
                smoke_test: true,
                initial_slide: 0,
            },
        );
        if ui.pages.len() != SLIDES.len() {
            return Err("carousel page count mismatch".to_string());
        }
        for page in &ui.pages {
            ui.carousel.scroll_to(page, false);
        }
        ui.window.destroy();
    }
    Ok(())
}

fn parse_slide_arg(raw: &str) -> Result<usize, String> {
    let n: usize = raw
        .parse()
        .map_err(|_| format!("invalid slide number: {raw}"))?;
    if !(1..=SLIDES.len()).contains(&n) {
        return Err(format!(
            "slide number {n} out of range (expected 1..={})",
            SLIDES.len()
        ));
    }
    Ok(n - 1)
}

fn main() -> ExitCode {
    let mut opts = LaunchOptions {
        first_boot: false,
        smoke_test: false,
        initial_slide: 0,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--version" => {
                println!("ringo-tour {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            "--help" | "-h" => {
                println!(
                    "ringo-tour [--first-boot] [--slide 1..={}] [--reset-state] [--self-check] [--smoke-test] [--version]",
                    SLIDES.len()
                );
                return ExitCode::SUCCESS;
            }
            "--first-boot" => opts.first_boot = true,
            "--slide" => {
                let Some(val) = args.next() else {
                    eprintln!("ringo-tour: --slide requires a number (1..={})", SLIDES.len());
                    return ExitCode::from(2);
                };
                match parse_slide_arg(&val) {
                    Ok(idx) => opts.initial_slide = idx,
                    Err(msg) => {
                        eprintln!("ringo-tour: {msg}");
                        return ExitCode::from(2);
                    }
                }
            }
            s if s.starts_with("--slide=") => {
                let val = &s["--slide=".len()..];
                match parse_slide_arg(val) {
                    Ok(idx) => opts.initial_slide = idx,
                    Err(msg) => {
                        eprintln!("ringo-tour: {msg}");
                        return ExitCode::from(2);
                    }
                }
            }
            "--reset-state" => {
                clear_tour_completed();
                println!("ringo-tour: first-boot marker reset");
                return ExitCode::SUCCESS;
            }
            "--self-check" => {
                return match run_self_check() {
                    Ok(()) => {
                        println!("ringo-tour self-check: ok");
                        ExitCode::SUCCESS
                    }
                    Err(e) => {
                        eprintln!("ringo-tour self-check failed: {e}");
                        ExitCode::FAILURE
                    }
                };
            }
            "--smoke-test" => opts.smoke_test = true,
            other => {
                eprintln!("ringo-tour: unknown option: {other}");
                return ExitCode::from(2);
            }
        }
    }

    if opts.first_boot && !opts.smoke_test && is_tour_completed() {
        return ExitCode::SUCCESS;
    }

    let flags = if opts.smoke_test {
        gio::ApplicationFlags::NON_UNIQUE
    } else {
        gio::ApplicationFlags::FLAGS_NONE
    };
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(flags)
        .build();
    app.connect_activate(move |a| {
        if let Some(existing) = a.active_window() {
            existing.present();
            return;
        }
        let ui = build_window(a, opts);
        ui.window.present();
        if opts.smoke_test {
            let app_clone = a.clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis(250), move || {
                app_clone.quit();
            });
        }
    });
    let code = app.run_with_args::<&str>(&[]);
    if code.value() == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tour_content_covers_all_required_topics() {
        validate_tour_content().expect("tour content validation failed");
    }

    #[test]
    fn parse_slide_arg_validates_bounds() {
        assert_eq!(parse_slide_arg("1"), Ok(0));
        assert_eq!(parse_slide_arg("7"), Ok(6));
        assert!(parse_slide_arg("0").is_err());
        assert!(parse_slide_arg("8").is_err());
        assert!(parse_slide_arg("abc").is_err());
    }

    #[test]
    fn stylesheet_parses_cleanly() {
        if gtk::init().is_err() {
            return;
        }
        assert!(app_common::validate_css(STYLE_CSS).is_ok());
    }
}
