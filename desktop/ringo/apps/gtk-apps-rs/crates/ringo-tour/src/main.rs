//! Ringo Welcome Tour (`org.ringo.Tour`) — Graphical first-boot onboarding & usage guide.
//!
//! Launches automatically on a user's first graphical login via
//! `ringo-tour-firstboot.service` (`--first-boot`) and remains accessible anytime from
//! Spotlight or the application launcher (`Ringo ツアーガイド`).

mod artwork;
mod content;

use std::cell::{Cell, RefCell};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::rc::Rc;

use adw::prelude::*;
use common_glass as glass;

use crate::artwork::build_hero_canvas;
use crate::content::{
    AI_PROMPT_EXAMPLES, DESKTOP_USAGE_CARDS, FIRST_BOOT_STEPS, FeatureCard,
    MANUAL_MAINTENANCE_CARDS, ManualCard, PromptExample, RINGO_FEATURES, SLIDES,
};

const APP_ID: &str = "org.ringo.Tour";
const STYLE_CSS: &str = include_str!("style.css");
const GLASS_SELECTORS: &[&str] = &["window.ringo-tour-window"];
const GLASS_LIGHT_RGB: (u8, u8, u8) = (246, 246, 248);
const GLASS_DARK_RGB: (u8, u8, u8) = (26, 29, 38);

const SETTINGS_BIN: &str = "/run/current-system/sw/bin/nixos-system-settings";
const SOFTWARE_BIN: &str = "/run/current-system/sw/bin/ringo-software";
const TERMINAL_BIN: &str = "/run/current-system/sw/bin/ringo-terminal";
const CLAUDE_BIN: &str = "/run/current-system/sw/bin/claude-desktop";
const CODEX_BIN: &str = "/run/current-system/sw/bin/chatgpt";
const ANTIGRAVITY_BIN: &str = "/run/current-system/sw/bin/antigravity";

#[derive(Debug, Clone, Copy)]
struct LaunchOptions {
    first_boot: bool,
    smoke_test: bool,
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

fn make_slide_shell(index: usize) -> (gtk::ScrolledWindow, gtk::Box) {
    let meta = &SLIDES[index];
    let inner = app_common::make_box(true, 10, "");
    inner.set_margin_start(26);
    inner.set_margin_end(26);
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

    // Graphical Cairo Hero Canvas
    inner.append(&build_hero_canvas(meta.scene));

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
    let mut pages = Vec::with_capacity(SLIDES.len());

    // Slide 0: Welcome & Features
    {
        let (scroll, body) = make_slide_shell(0);
        body.append(&make_two_col_grid(RINGO_FEATURES));
        pages.push(scroll.upcast());
    }

    // Slide 1: Basic Desktop Usage
    {
        let (scroll, body) = make_slide_shell(1);
        body.append(&make_two_col_grid(DESKTOP_USAGE_CARDS));
        let actions = app_common::make_box(false, 8, "");
        let open_settings = gtk::Button::with_label("システム設定を開く");
        open_settings.add_css_class("suggested-action");
        let w1 = win.clone();
        open_settings.connect_clicked(move |_| {
            spawn_detached(&w1, "システム設定", SETTINGS_BIN, "nixos-system-settings", &[], None);
        });
        actions.append(&open_settings);

        let open_sp = gtk::Button::with_label("Ringo SPモード（AI 拡張）を開く");
        let w2 = win.clone();
        open_sp.connect_clicked(move |_| {
            spawn_detached(
                &w2,
                "システム設定 (システム)",
                SETTINGS_BIN,
                "nixos-system-settings",
                &["--panel", "system"],
                None,
            );
        });
        actions.append(&open_sp);
        body.append(&actions);
        pages.push(scroll.upcast());
    }

    // Slide 2: First-Boot Recommendation — Bulk Software Update
    {
        let (scroll, body) = make_slide_shell(2);

        let callout = app_common::make_box(true, 4, "tour-callout-ok");
        callout.append(&app_common::make_label(
            "初回起動時の最優先おすすめ操作：ソフトウェアアップデートの一括実行",
            "tour-callout-ok-title",
            true,
            false,
            false,
        ));
        callout.append(&app_common::make_label(
            "OS 本体・Flatpak アプリ・Ringo 独自アプリをまとめて最新化しておくと、以降の作業やアプリ追加がもっとも安定します。ネットワーク接続後、下のボタンからすぐ実行できます。",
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

    // Slide 3: Daily Maintenance & Installing New Apps (AI Agent Recommended)
    {
        let (scroll, body) = make_slide_shell(3);

        let callout = app_common::make_box(true, 4, "tour-callout-ok");
        callout.append(&app_common::make_label(
            "推奨：日常の保守作業もアプリの新規インストールも AI エージェントへ任せましょう",
            "tour-callout-ok-title",
            true,
            false,
            false,
        ));
        callout.append(&app_common::make_label(
            "Claude Code・Codex・Antigravity は /etc/nixos の構成ルールを理解し、最適なパッケージ方式の選定・宣言ファイル編集・ビルド事前検証・反映コマンド案内まで安全に行ってくれます。下のプロンプト例をコピーしてそのままお使いください。",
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
            "コピーしたプロンプトの貼り付け先（標準搭載 AI エージェント）",
            "tour-card-title",
            true,
            false,
            false,
        ));
        launch_card.append(&app_common::make_label(
            "デスクトップアプリまたは /etc/nixos で開いた端末（`claude` / `codex` / `agy`）に貼り付けて送信してください。GPU や VM などの本格的な機能追加は「Ringo SPモード」に専用プロンプト集があります。",
            "tour-card-body",
            true,
            false,
            false,
        ));
        launch_card.append(&build_agent_launcher_row(win));
        body.append(&launch_card);

        pages.push(scroll.upcast());
    }

    // Slide 4: Manual Maintenance Guide (Not Recommended / Advanced)
    {
        let (scroll, body) = make_slide_shell(4);

        let warn = app_common::make_box(true, 4, "tour-callout-warn");
        warn.append(&app_common::make_label(
            "⚠ 手動保守は非推奨です（通常は前ページの AI エージェントをご利用ください）",
            "tour-callout-warn-title",
            true,
            false,
            false,
        ));
        warn.append(&app_common::make_label(
            "NixOS では宣言ファイル（/etc/nixos）の構文ミス・重複宣言・新規ファイルの `git add -N` 漏れ・命令的コマンド（`nix-env -i` 等）による不整合で更新に失敗する落とし穴があります。以下は手動で管理・復旧したい上級者向けの詳細リファレンスです。",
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

    // Slide 5: Ready to Start + Quick Actions
    {
        let (scroll, body) = make_slide_shell(5);

        let checklist = app_common::make_box(true, 8, "tour-card");
        checklist.append(&app_common::make_label(
            "初回スタートのおすすめアクション",
            "tour-card-title",
            true,
            false,
            false,
        ));
        checklist.append(&app_common::make_label(
            "• まず「ソフトウェアアップデート」でシステムとアプリを一括最新化\n\
• 日常の保守やアプリ追加は Claude・Codex・Antigravity へ依頼（GUI で Flatpak を探す場合は「Ringo ソフトウェア」も利用可能）\n\
• ハードウェア最適化や開発・ゲーム環境拡張は「システム設定 → システム → Ringo SPモード」の専用プロンプトを活用\n\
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
        let b_upd = gtk::Button::with_label("ソフトウェアアップデートを開く");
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

        let b_sp = gtk::Button::with_label("Ringo SPモードを開く");
        let w2 = win.clone();
        b_sp.connect_clicked(move |_| {
            spawn_detached(
                &w2,
                "Ringo SPモード",
                SETTINGS_BIN,
                "nixos-system-settings",
                &["--panel", "system"],
                None,
            );
        });
        row1.append(&b_sp);

        let b_app = gtk::Button::with_label("外観をカスタマイズ");
        let w3 = win.clone();
        b_app.connect_clicked(move |_| {
            spawn_detached(
                &w3,
                "外観設定",
                SETTINGS_BIN,
                "nixos-system-settings",
                &["--panel", "appearance"],
                None,
            );
        });
        row1.append(&b_app);

        let b_sw = gtk::Button::with_label("Ringo ソフトウェア");
        let w4 = win.clone();
        b_sw.connect_clicked(move |_| {
            spawn_detached(&w4, "Ringo ソフトウェア", SOFTWARE_BIN, "ringo-software", &[], None);
        });
        row1.append(&b_sw);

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
        .default_width(900)
        .default_height(680)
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
        if idx == 0 {
            btn.add_css_class("is-current");
        }
        tabs_box.append(&btn);
        tab_buttons.push(btn);
    }
    header.set_title_widget(Some(&tabs_box));
    root.append(&header);

    // Carousel of all 6 graphical slides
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

    let center_box = app_common::make_box(false, 10, "");
    center_box.set_hexpand(true);
    center_box.set_halign(gtk::Align::Center);
    let dots = adw::CarouselIndicatorDots::new();
    dots.set_carousel(Some(&carousel));
    center_box.append(&dots);
    let counter_lbl = gtk::Label::new(Some(&format!("1 / {}", SLIDES.len())));
    counter_lbl.add_css_class("tour-page-counter");
    center_box.append(&counter_lbl);
    footer.append(&center_box);

    let nav_box = app_common::make_box(false, 8, "");
    let prev_btn = gtk::Button::with_label("戻る");
    prev_btn.set_sensitive(false);
    let next_btn = gtk::Button::with_label("次へ");
    next_btn.add_css_class("suggested-action");
    nav_box.append(&prev_btn);
    nav_box.append(&next_btn);
    footer.append(&nav_box);
    root.append(&footer);

    window.set_content(Some(&root));

    let current_idx = Rc::new(Cell::new(0usize));
    let pages_rc = Rc::new(pages.clone());
    let tabs_rc = Rc::new(tab_buttons);
    let total = SLIDES.len();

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
    if SLIDES.len() != 6 {
        return Err(format!("expected 6 slides, got {}", SLIDES.len()));
    }
    if RINGO_FEATURES.len() < 4 || DESKTOP_USAGE_CARDS.len() < 4 || FIRST_BOOT_STEPS.len() < 3 {
        return Err("missing expected tour feature/usage cards".to_string());
    }
    if AI_PROMPT_EXAMPLES.len() < 3 {
        return Err("missing AI prompt examples".to_string());
    }
    let has_daily = AI_PROMPT_EXAMPLES
        .iter()
        .any(|p| p.prompt.contains("保守") && p.prompt.contains("nix-collect-garbage"));
    let has_install = AI_PROMPT_EXAMPLES
        .iter()
        .any(|p| p.prompt.contains("modules/packages.nix") && p.prompt.contains("modules/flatpak.nix"));
    if !has_daily || !has_install {
        return Err("AI prompt examples must cover daily maintenance and new app installation".to_string());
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
    ] {
        if !manual_joined.contains(required) {
            return Err(format!("manual maintenance guide missing '{required}'"));
        }
    }
    Ok(())
}

fn run_self_check() -> Result<(), String> {
    validate_tour_content()?;
    if gtk::init().is_ok() {
        let _ = adw::init();
        app_common::validate_css(STYLE_CSS)
            .map_err(|errs| format!("CSS error: {}", errs.join("; ")))?;
        let app = adw::Application::builder()
            .application_id(APP_ID)
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        let ui = build_window(
            &app,
            LaunchOptions {
                first_boot: true,
                smoke_test: true,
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

fn main() -> ExitCode {
    let mut opts = LaunchOptions {
        first_boot: false,
        smoke_test: false,
    };
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--version" => {
                println!("ringo-tour {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            "--help" | "-h" => {
                println!("ringo-tour [--first-boot] [--reset-state] [--self-check] [--smoke-test] [--version]");
                return ExitCode::SUCCESS;
            }
            "--first-boot" => opts.first_boot = true,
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
    fn stylesheet_parses_cleanly() {
        if gtk::init().is_err() {
            return;
        }
        assert!(app_common::validate_css(STYLE_CSS).is_ok());
    }
}
