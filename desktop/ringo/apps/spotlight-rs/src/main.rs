//! Ringo Spotlight の Rust 版。
//!
//! Ringo デスクトップの Liquid Glass 基準 (style.css は USER+1 = 801、
//! glass.rs は USER+2 = 802、tokens.json の角丸 24px / 表面色・Matugen 連動):
//! - Liquid Glass パネル (.spotlight-panel、角丸 24px、ライト/ダーク自動追従、glass-tint / Matugen 追従)
//! - 検索欄 (虫眼鏡/✦ クロスフェード、枠なし Entry、スピナー、AI 切替チップ/ポップオーバー、検索/質問カプセル)
//! - 区分バー (すべて / アプリ / ファイル / Music / アクション / 設定 / Web、Ctrl+1..7)
//! - 並列ストリーミング検索 (アプリ・履歴・D-Bus・Music・Web・クイックアクション・`>` コマンド実行)
//! - 実アイコン (GIcon / GVariant / アルバムアート 40px)
//! - 右クリックメニュー (.spotlight-menu / Ctrl+K / Menu / Shift+F10) と Ctrl+Enter (場所表示)
//! - 答えのカード (.spotlight-answer、2 段 Revealer、コピー・続けて質問・キャンセル時プロセス終了)
//! - Music 非同期再生とフッター進捗/キートップ案内表示
//! - SystemGeneration 監視 (/run/current-system の切替検知で自動再読込)

mod artwork;
mod ask;
mod files;
mod generation;
mod glass;
mod music;
mod providers;
mod recent;
mod web;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use adw::prelude::*;
use glib::translate::IntoGlib;
use serde_json::Value;

use providers::{category_label, AppEntry, Payload, Result, ShellProviderInfo};

/// Music クライアントは検索ワーカーと有効化で共有する (15 秒キャッシュ)。
fn music_client() -> &'static Arc<music::MusicClient> {
    static CLIENT: OnceLock<Arc<music::MusicClient>> = OnceLock::new();
    CLIENT.get_or_init(|| Arc::new(music::MusicClient::new()))
}

const APP_ID: &str = "org.nixos.Spotlight";
const APP_NAME: &str = "Ringo Spotlight";
const ALL_APPS_QUERY: &str = "アプリ";

const DEBOUNCE_MS: u64 = 90;
const COLLAPSED_HEIGHT: i32 = 112;
const ANSWER_REVEAL_MS: u32 = 220;
const ANSWER_BODY_REVEAL_MS: u32 = 200;
const MODE_FADE_MS: u32 = 150;

const MODE_SEARCH: &str = "search";
const MODE_ASK: &str = "ask";

const SEARCH_PLACEHOLDER: &str = "アプリ、ファイル、音楽、設定を検索";
const ASK_CATEGORY: &str = "ask";
const ASK_SECTION_TITLE: &str = "質問";

const STYLE_PRIORITY: u32 = gtk::STYLE_PROVIDER_PRIORITY_USER + 1;
const GLASS_PRIORITY: u32 = STYLE_PRIORITY + 1;
const GLASS_LIGHT_RGB: (u8, u8, u8) = (246, 246, 248);
const GLASS_DARK_RGB: (u8, u8, u8) = (38, 41, 49);

const SCOPES: &[(&str, &str, &str)] = &[
    ("all", "すべて", "system-search-symbolic"),
    ("app", "アプリ", "view-app-grid-symbolic"),
    ("file", "ファイル", "folder-symbolic"),
    ("music", "Music", "audio-x-generic-symbolic"),
    ("action", "アクション", "system-run-symbolic"),
    ("setting", "設定", "emblem-system-symbolic"),
    ("web", "Web", "web-browser-symbolic"),
];

const STYLE_CSS: &str = include_str!("style.css");

#[derive(Clone)]
struct Config {
    window_width: i32,
    results_max_height: i32,
    max_per_category: usize,
    resizable: bool,
    ask_backend: String,
    ask_timeout: u64,
}

impl Config {
    fn load() -> Self {
        let values: Value = std::fs::read(ask::config_path())
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_else(|| serde_json::json!({}));

        let positive = |key: &str, default: i32| -> i32 {
            values
                .get(key)
                .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
                .filter(|&n| n > 0 && n <= i32::MAX as i64)
                .map(|n| n as i32)
                .unwrap_or(default)
        };

        let ask_backend = ask::normalize_backend(
            values
                .get("ask_backend")
                .and_then(Value::as_str)
                .unwrap_or("claude"),
        );

        Config {
            window_width: positive("window_width", 760),
            results_max_height: positive("results_max_height", 720),
            max_per_category: positive("max_per_category", 12) as usize,
            resizable: values
                .get("resizable")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            ask_backend,
            ask_timeout: positive("ask_timeout", 90) as u64,
        }
    }
}

fn in_scope(category: &str, scope: &str) -> bool {
    scope == "all"
        || category.strip_prefix("recent-").unwrap_or(category) == scope
        || (scope == "music" && category.starts_with("music-"))
}

fn section_rank(category: &str, ask_row_first: bool) -> i32 {
    if category == ASK_CATEGORY {
        return if ask_row_first {
            -1
        } else {
            providers::CATEGORY_ORDER.len() as i32 + 1
        };
    }
    providers::CATEGORY_ORDER
        .iter()
        .position(|&c| c == category)
        .map(|i| i as i32)
        .unwrap_or(providers::CATEGORY_ORDER.len() as i32)
}

fn install_style(display: &gtk::gdk::Display) -> gtk::CssProvider {
    let provider = gtk::CssProvider::new();
    provider.load_from_data(STYLE_CSS);
    glass::bind_color_scheme(display, &provider);
    gtk::style_context_add_provider_for_display(display, &provider, STYLE_PRIORITY);
    provider
}

fn install_glass(display: &gtk::gdk::Display) -> Option<glass::GlassStyle> {
    glass::install(
        display,
        glass::find_settings("nix-spotlight-rs"),
        &["window.spotlight-window .spotlight-panel"],
        &["popover.spotlight-popover > contents"],
        GLASS_LIGHT_RGB,
        GLASS_DARK_RGB,
        GLASS_PRIORITY,
    )
}

fn main() -> anyhow::Result<()> {
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_COMMAND_LINE)
        .build();

    let shell: Rc<RefCell<Option<Rc<Shell>>>> = Rc::new(RefCell::new(None));
    let glass_holder: Rc<RefCell<Option<glass::GlassStyle>>> = Rc::new(RefCell::new(None));
    let style_holder: Rc<RefCell<Option<gtk::CssProvider>>> = Rc::new(RefCell::new(None));
    let sys_gen: Rc<RefCell<Option<Rc<generation::SystemGeneration>>>> =
        Rc::new(RefCell::new(None));

    let quit_if_stale: Rc<dyn Fn()> = {
        let app_weak = app.downgrade();
        let shell = Rc::clone(&shell);
        let sys_gen = Rc::clone(&sys_gen);
        Rc::new(move || {
            let Some(gen_watcher) = sys_gen.borrow().as_ref().cloned() else {
                return;
            };
            if !gen_watcher.changed() {
                return;
            }
            if let Some(s) = shell.borrow().as_ref() {
                if s.window.is_visible() {
                    return;
                }
            }
            if let Some(app) = app_weak.upgrade() {
                app.quit();
            }
        })
    };

    app.connect_startup({
        let glass_holder = Rc::clone(&glass_holder);
        let style_holder = Rc::clone(&style_holder);
        let sys_gen = Rc::clone(&sys_gen);
        let quit_if_stale = Rc::clone(&quit_if_stale);
        move |_app| {
            let watcher = Rc::new(generation::SystemGeneration::new(
                {
                    let quit_if_stale = Rc::clone(&quit_if_stale);
                    move || quit_if_stale()
                },
                None,
            ));
            *sys_gen.borrow_mut() = Some(watcher);

            if let Some(display) = gtk::gdk::Display::default() {
                *style_holder.borrow_mut() = Some(install_style(&display));
                *glass_holder.borrow_mut() = install_glass(&display);
            }
        }
    });

    app.connect_activate({
        let shell = Rc::clone(&shell);
        let glass_holder = Rc::clone(&glass_holder);
        let quit_if_stale = Rc::clone(&quit_if_stale);
        move |app| {
            if let Some(display) = gtk::gdk::Display::default() {
                glass::refresh_accent_style(&display);
            }
            if let Some(g) = glass_holder.borrow().as_ref() {
                g.reload();
            }
            let mut guard = shell.borrow_mut();
            let shell = match guard.as_ref() {
                Some(shell) => Rc::clone(shell),
                None => {
                    let config = Config::load();
                    let shell = Rc::new(Shell::new(app, config, Rc::clone(&quit_if_stale)));
                    shell.connect_signals();
                    *guard = Some(Rc::clone(&shell));
                    shell
                }
            };
            shell.present_search("");
        }
    });

    app.connect_command_line({
        let shell = Rc::clone(&shell);
        let sys_gen = Rc::clone(&sys_gen);
        move |app, command_line| {
            let window_hidden = shell
                .borrow()
                .as_ref()
                .map(|s| !s.window.is_visible())
                .unwrap_or(true);
            if window_hidden
                && sys_gen
                    .borrow()
                    .as_ref()
                    .is_some_and(|g| g.changed())
            {
                // switch 後に古い一覧を出さず、新しいプロセスとして再起動する。
                #[cfg(unix)]
                if let Ok(exe) = std::env::current_exe() {
                    use std::os::unix::process::CommandExt;
                    let args: Vec<std::ffi::OsString> =
                        command_line.arguments().into_iter().skip(1).collect();
                    let _ = std::process::Command::new(exe).args(args).exec();
                }
            }

            let argv = command_line.arguments();
            let query = if argv
                .iter()
                .any(|a| a.to_string_lossy() == "--all-apps")
            {
                ALL_APPS_QUERY
            } else {
                ""
            };
            app.activate();
            if let Some(shell) = shell.borrow().as_ref() {
                shell.present_search(query);
            }
            0
        }
    });

    app.run();
    Ok(())
}

/// GLib のタイマーを安全に解除する。
/// `SourceId::remove()` は既に `ControlFlow::Break` で消えた ID に対して呼ぶと
/// panic するため、`find_source_by_id` で存在を確認してから `destroy()` する。
fn remove_source_safely(id: glib::SourceId) {
    if let Some(source) = glib::MainContext::default().find_source_by_id(&id) {
        source.destroy();
    }
}

/// 一覧の 1 行の見た目の状態 (Python 版 ResultRow / AskRow 相当)。
struct Row {
    widget: gtk::Box,
    accessory: gtk::Label,
    artwork_poll: Rc<RefCell<Option<glib::SourceId>>>,
}

impl Row {
    fn new(result: &Result) -> Self {
        let widget = gtk::Box::new(gtk::Orientation::Horizontal, 11);
        widget.add_css_class("spotlight-row");

        let is_ask = result.category == ASK_CATEGORY;
        let mut artwork_icon: Option<gtk::Image> = None;

        if is_ask {
            widget.add_css_class("spotlight-ask-row");
            let badge = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            badge.add_css_class("spotlight-ask-badge");
            badge.set_halign(gtk::Align::Center);
            badge.set_valign(gtk::Align::Center);
            let glyph = gtk::Label::new(Some("✦"));
            glyph.add_css_class("spotlight-ask-glyph");
            glyph.set_hexpand(true);
            glyph.set_halign(gtk::Align::Center);
            glyph.set_valign(gtk::Align::Center);
            badge.append(&glyph);
            widget.append(&badge);
        } else {
            let icon = gtk::Image::new();
            icon.set_pixel_size(if result.category.starts_with("music-") {
                40
            } else {
                28
            });
            let resolved_gicon = result
                .gicon_variant
                .as_ref()
                .and_then(gio::Icon::deserialize)
                .or_else(|| {
                    result
                        .gicon_str
                        .as_deref()
                        .and_then(|s| gio::Icon::for_string(s).ok())
                });
            if let Some(gicon) = resolved_gicon {
                icon.set_from_gicon(&gicon);
            } else {
                icon.set_icon_name(Some(&result.icon_name));
            }
            icon.add_css_class("spotlight-row-icon");
            if !result.artwork.is_empty() {
                icon.add_css_class("spotlight-artwork");
                artwork_icon = Some(icon.clone());
            }
            widget.append(&icon);
        }

        let text = gtk::Box::new(gtk::Orientation::Vertical, 1);
        text.set_hexpand(true);
        text.set_valign(gtk::Align::Center);

        let title = gtk::Label::new(Some(&result.title));
        title.set_xalign(0.0);
        title.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        title.add_css_class("spotlight-row-title");
        text.append(&title);

        if !result.subtitle.is_empty() {
            let subtitle = gtk::Label::new(Some(&result.subtitle));
            subtitle.set_xalign(0.0);
            subtitle.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            subtitle.add_css_class("spotlight-row-subtitle");
            text.append(&subtitle);
        }
        widget.append(&text);

        let accessory = gtk::Label::new(Some(""));
        accessory.add_css_class("spotlight-row-accessory");
        accessory.set_valign(gtk::Align::Center);
        accessory.set_visible(false);
        widget.append(&accessory);

        let row = Row {
            widget,
            accessory,
            artwork_poll: Rc::new(RefCell::new(None)),
        };
        if let Some(icon) = artwork_icon {
            row.start_artwork(&result.artwork, &icon);
        }
        row
    }

    fn start_artwork(&self, source: &str, icon: &gtk::Image) {
        let source = source.to_string();
        let (tx, rx) = std::sync::mpsc::channel::<Option<Vec<u8>>>();
        std::thread::spawn(move || {
            let _ = tx.send(artwork::fetch(&source));
        });
        let icon = icon.clone();
        let poll_slot = Rc::clone(&self.artwork_poll);
        let poll = glib::timeout_add_local(std::time::Duration::from_millis(80), move || {
            match rx.try_recv() {
                Ok(data) => {
                    *poll_slot.borrow_mut() = None;
                    if let Some(texture) = data.as_deref().and_then(artwork::texture) {
                        icon.set_paintable(Some(&texture));
                        icon.set_pixel_size(artwork::SIZE);
                    }
                    glib::ControlFlow::Break
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    *poll_slot.borrow_mut() = None;
                    glib::ControlFlow::Break
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            }
        });
        if let Some(old) = self.artwork_poll.borrow_mut().replace(poll) {
            remove_source_safely(old);
        }
    }

    fn stop_artwork(&self) {
        if let Some(poll) = self.artwork_poll.borrow_mut().take() {
            remove_source_safely(poll);
        }
    }

    fn set_selected(&self, selected: bool) {
        if selected {
            self.widget.add_css_class("selected");
            self.accessory.set_label("↩");
            self.accessory.set_visible(true);
        } else {
            self.widget.remove_css_class("selected");
            self.accessory.set_label("");
            self.accessory.set_visible(false);
        }
    }
}

fn make_key_hint(key: &str, desc: &str) -> gtk::Box {
    let box_ = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    box_.set_valign(gtk::Align::Center);
    let kbd = gtk::Label::new(Some(key));
    kbd.add_css_class("spotlight-kbd");
    box_.append(&kbd);
    let lbl = gtk::Label::new(Some(desc));
    lbl.add_css_class("spotlight-footer-label");
    box_.append(&lbl);
    box_
}

/// 並べ替え時に手動選択していた行を見失わないための識別キー。
fn row_key(result: &Result) -> (String, String, String) {
    (
        result.category.clone(),
        result.title.clone(),
        result.subtitle.clone(),
    )
}

/// アプリ全体で 1 つの窓と検索の状態 (Python 版 SpotlightWindow 相当)。
struct Shell {
    config: RefCell<Config>,
    quit_if_stale: Rc<dyn Fn()>,
    apps_cache: Arc<Vec<AppEntry>>,
    shell_providers: Arc<Vec<ShellProviderInfo>>,

    window: adw::ApplicationWindow,
    header_box: gtk::Box,
    search_box: gtk::Box,
    lead: gtk::Stack,
    entry: gtk::Entry,
    spinner: gtk::Spinner,
    agent_button: gtk::MenuButton,
    agent_popover: gtk::Popover,
    agent_items: RefCell<Vec<(&'static str, gtk::Button, gtk::Label)>>,
    mode_buttons: HashMap<&'static str, gtk::ToggleButton>,
    subbar: gtk::Stack,
    scope_buttons: HashMap<&'static str, gtk::ToggleButton>,
    ask_hint_label: gtk::Label,

    // 答えのカード
    answer_revealer: gtk::Revealer,
    answer_card: gtk::Box,
    answer_title: gtk::Label,
    answer_spinner: gtk::Spinner,
    answer_meta: gtk::Label,
    answer_body: gtk::Revealer,
    answer_scroller: gtk::ScrolledWindow,
    answer_label: gtk::Label,
    copy_content: adw::ButtonContent,
    copy_button: gtk::Button,
    follow_button: gtk::Button,
    answer_hint: gtk::Label,

    // 結果一覧・フッター
    scroller: gtk::ScrolledWindow,
    results_box: gtk::Box,
    footer: gtk::Box,
    footer_label: gtk::Label,

    // 状態
    mode: RefCell<&'static str>,
    scope: RefCell<&'static str>,
    rows: RefCell<Vec<Row>>,
    results: RefCell<Vec<Result>>,
    accumulated: RefCell<Vec<Result>>,
    ask_row_first: Cell<bool>,
    selected: Cell<i32>,
    selection_is_manual: Cell<bool>,
    requested_height: Cell<i32>,
    closing: Cell<bool>,
    menu_open: Cell<bool>,
    menu_popover: RefCell<Option<gtk::Popover>>,
    measuring: Cell<bool>,
    answer_waiting: Cell<bool>,
    ask_busy: Cell<bool>,
    ask_generation: Cell<u64>,
    ask_cancel: RefCell<Option<Arc<AtomicBool>>>,
    ask_history: RefCell<Vec<(String, String)>>,
    activation_pending: Cell<bool>,
    interaction_generation: Cell<u64>,

    // 非同期タイマー
    generation: Rc<Cell<u64>>,
    debounce: RefCell<Option<glib::SourceId>>,
    poll: RefCell<Option<glib::SourceId>>,
    ask_poll: RefCell<Option<glib::SourceId>>,
    music_poll: RefCell<Option<glib::SourceId>>,
    copy_reset: RefCell<Option<glib::SourceId>>,
}

impl Shell {
    fn new(app: &adw::Application, config: Config, quit_if_stale: Rc<dyn Fn()>) -> Self {
        let apps_cache = Arc::new(providers::load_apps());
        let shell_providers = Arc::new(providers::load_shell_providers());

        let window = adw::ApplicationWindow::new(app);
        window.set_title(Some(APP_NAME));
        window.set_default_size(config.window_width, COLLAPSED_HEIGHT);
        window.set_resizable(config.resizable);
        window.add_css_class("spotlight-window");
        window.remove_css_class("background");

        let panel = gtk::Box::new(gtk::Orientation::Vertical, 0);
        panel.add_css_class("spotlight-panel");

        // --- 検索欄 ---
        let search_box = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        search_box.add_css_class("spotlight-search");

        let lead = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .transition_duration(MODE_FADE_MS)
            .build();
        lead.set_valign(gtk::Align::Center);
        let search_icon = gtk::Image::from_icon_name("system-search-symbolic");
        search_icon.set_pixel_size(20);
        search_icon.add_css_class("spotlight-search-icon");
        lead.add_named(&search_icon, Some(MODE_SEARCH));
        let ask_lead = gtk::Label::new(Some("✦"));
        ask_lead.add_css_class("spotlight-ask-lead");
        lead.add_named(&ask_lead, Some(MODE_ASK));
        search_box.append(&lead);

        let entry = gtk::Entry::new();
        entry.set_hexpand(true);
        entry.add_css_class("spotlight-entry");
        entry.set_placeholder_text(Some(SEARCH_PLACEHOLDER));
        entry.set_has_frame(false);
        search_box.append(&entry);

        let spinner = gtk::Spinner::new();
        spinner.add_css_class("spotlight-spinner");
        spinner.set_valign(gtk::Align::Center);
        search_box.append(&spinner);

        let agent_button = gtk::MenuButton::new();
        agent_button.set_label(ask::backend_label(&config.ask_backend));
        agent_button.set_tooltip_text(Some("質問に答える AI を選択 (Ctrl+,)"));
        agent_button.add_css_class("flat");
        agent_button.add_css_class("spotlight-agent-btn");
        agent_button.set_valign(gtk::Align::Center);
        let agent_popover = gtk::Popover::new();
        agent_popover.add_css_class("spotlight-popover");
        agent_popover.set_has_arrow(false);
        agent_button.set_popover(Some(&agent_popover));
        search_box.append(&agent_button);

        let mode_box = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        mode_box.add_css_class("spotlight-mode");
        mode_box.set_valign(gtk::Align::Center);
        let mut mode_buttons = HashMap::new();
        let mut first_mode: Option<gtk::ToggleButton> = None;
        for (mode, tooltip) in [
            (MODE_SEARCH, "検索 (Tab で切り替え)"),
            (MODE_ASK, "質問 (Tab で切り替え)"),
        ] {
            let button = gtk::ToggleButton::new();
            button.set_tooltip_text(Some(tooltip));
            if mode == MODE_SEARCH {
                let img = gtk::Image::from_icon_name("system-search-symbolic");
                img.set_pixel_size(13);
                button.set_child(Some(&img));
            } else {
                let glyph = gtk::Label::new(Some("✦"));
                glyph.add_css_class("spotlight-mode-glyph");
                button.set_child(Some(&glyph));
            }
            button.add_css_class("flat");
            button.add_css_class(&format!("spotlight-mode-{mode}"));
            button.set_focus_on_click(false);
            button.set_can_focus(false);
            if let Some(ref first) = first_mode {
                button.set_group(Some(first));
            } else {
                button.set_active(true);
                first_mode = Some(button.clone());
            }
            mode_box.append(&button);
            mode_buttons.insert(mode, button);
        }
        search_box.append(&mode_box);
        let header_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        header_box.add_css_class("spotlight-header");
        header_box.append(&search_box);

        // --- 区分バー / 質問案内 ---
        let scope_bar = gtk::Box::new(gtk::Orientation::Horizontal, 5);
        scope_bar.add_css_class("spotlight-scopes");
        let mut scope_buttons = HashMap::new();
        let mut first_scope: Option<gtk::ToggleButton> = None;
        for (index, &(scope, label, icon)) in SCOPES.iter().enumerate() {
            let button = gtk::ToggleButton::new();
            button.set_tooltip_text(Some(&format!("{label} (Ctrl+{})", index + 1)));
            button.set_focus_on_click(false);
            let content = gtk::Box::new(gtk::Orientation::Horizontal, 5);
            let img = gtk::Image::from_icon_name(icon);
            img.set_pixel_size(14);
            content.append(&img);
            content.append(&gtk::Label::new(Some(label)));
            button.set_child(Some(&content));
            button.add_css_class("flat");
            if let Some(ref first) = first_scope {
                button.set_group(Some(first));
            } else {
                button.set_active(true);
                first_scope = Some(button.clone());
            }
            scope_bar.append(&button);
            scope_buttons.insert(scope, button);
        }

        let ask_hint_box = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        ask_hint_box.add_css_class("spotlight-ask-hint");
        let ask_hint_label = gtk::Label::new(Some(&format!(
            "{} に質問",
            ask::backend_label(&config.ask_backend)
        )));
        ask_hint_label.set_xalign(0.0);
        ask_hint_label.set_hexpand(true);
        ask_hint_label.set_valign(gtk::Align::Center);
        ask_hint_box.append(&ask_hint_label);
        ask_hint_box.append(&make_key_hint("↩", "送信"));
        ask_hint_box.append(&make_key_hint("Tab", "検索に戻る"));

        let subbar = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .transition_duration(MODE_FADE_MS)
            .build();
        subbar.add_named(&scope_bar, Some(MODE_SEARCH));
        subbar.add_named(&ask_hint_box, Some(MODE_ASK));
        header_box.append(&subbar);
        panel.append(&header_box);

        // --- 答えのカード (質問モード) ---
        let answer_revealer = gtk::Revealer::builder()
            .transition_type(gtk::RevealerTransitionType::SlideDown)
            .transition_duration(ANSWER_REVEAL_MS)
            .build();

        let answer_card = gtk::Box::new(gtk::Orientation::Vertical, 0);
        answer_card.add_css_class("spotlight-answer");

        let answer_header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        answer_header.add_css_class("spotlight-answer-header");
        let answer_glyph = gtk::Label::new(Some("✦"));
        answer_glyph.add_css_class("spotlight-answer-glyph");
        answer_header.append(&answer_glyph);
        let answer_title = gtk::Label::new(Some("回答"));
        answer_title.set_xalign(0.0);
        answer_title.add_css_class("spotlight-answer-title");
        answer_header.append(&answer_title);
        let answer_spinner = gtk::Spinner::new();
        answer_spinner.add_css_class("spotlight-answer-spinner");
        answer_spinner.set_valign(gtk::Align::Center);
        answer_header.append(&answer_spinner);
        let answer_meta = gtk::Label::new(Some(""));
        answer_meta.set_xalign(1.0);
        answer_meta.set_hexpand(true);
        answer_meta.add_css_class("spotlight-answer-meta");
        answer_header.append(&answer_meta);
        answer_card.append(&answer_header);

        let answer_body = gtk::Revealer::builder()
            .transition_type(gtk::RevealerTransitionType::SlideDown)
            .transition_duration(ANSWER_BODY_REVEAL_MS)
            .build();
        let body_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        body_box.add_css_class("spotlight-answer-content");

        let answer_scroller = gtk::ScrolledWindow::new();
        answer_scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        answer_scroller.set_propagate_natural_height(true);
        answer_scroller.set_max_content_height((config.results_max_height - 260).max(160));
        let answer_label = gtk::Label::new(None);
        answer_label.set_xalign(0.0);
        answer_label.set_yalign(0.0);
        answer_label.set_wrap(true);
        answer_label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        answer_label.set_selectable(true);
        answer_label.add_css_class("spotlight-answer-body");
        answer_scroller.set_child(Some(&answer_label));
        body_box.append(&answer_scroller);

        let actions_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        actions_box.add_css_class("spotlight-answer-actions");
        let copy_content = adw::ButtonContent::builder()
            .icon_name("edit-copy-symbolic")
            .label("コピー")
            .build();
        let copy_button = gtk::Button::new();
        copy_button.set_child(Some(&copy_content));
        copy_button.add_css_class("spotlight-answer-action");
        copy_button.set_focus_on_click(false);
        actions_box.append(&copy_button);

        let follow_content = adw::ButtonContent::builder()
            .icon_name("mail-reply-sender-symbolic")
            .label("続けて質問")
            .build();
        let follow_button = gtk::Button::new();
        follow_button.set_child(Some(&follow_content));
        follow_button.add_css_class("spotlight-answer-action");
        follow_button.set_focus_on_click(false);
        actions_box.append(&follow_button);

        let answer_hint = gtk::Label::new(Some(""));
        answer_hint.set_xalign(1.0);
        answer_hint.set_hexpand(true);
        answer_hint.add_css_class("spotlight-answer-meta");
        answer_hint.set_valign(gtk::Align::Center);
        actions_box.append(&answer_hint);
        body_box.append(&actions_box);

        answer_body.set_child(Some(&body_box));
        answer_card.append(&answer_body);
        answer_revealer.set_child(Some(&answer_card));
        panel.append(&answer_revealer);

        // --- 結果一覧 ---
        let results_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let scroller = gtk::ScrolledWindow::new();
        scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroller.set_child(Some(&results_box));
        scroller.add_css_class("spotlight-results");
        scroller.set_propagate_natural_height(true);
        scroller.set_max_content_height(config.results_max_height);
        scroller.set_vexpand(true);
        scroller.set_visible(false);
        panel.append(&scroller);

        // --- 下端の帯 ---
        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        footer.add_css_class("spotlight-footer");
        let footer_label = gtk::Label::new(Some(""));
        footer_label.set_xalign(0.0);
        footer_label.add_css_class("spotlight-footer-label");
        footer_label.set_hexpand(true);
        footer.append(&footer_label);
        let footer_hints = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        footer_hints.add_css_class("spotlight-footer-hints");
        footer_hints.append(&make_key_hint("↑↓", "選択"));
        footer_hints.append(&make_key_hint("↩", "開く"));
        footer_hints.append(&make_key_hint("Ctrl+↩", "場所"));
        footer_hints.append(&make_key_hint("Ctrl+K", "操作"));
        footer.append(&footer_hints);
        footer.set_visible(false);
        panel.append(&footer);

        window.set_content(Some(&panel));

        Shell {
            config: RefCell::new(config),
            quit_if_stale,
            apps_cache,
            shell_providers,
            window,
            header_box,
            search_box,
            lead,
            entry,
            spinner,
            agent_button,
            agent_popover,
            agent_items: RefCell::new(Vec::new()),
            mode_buttons,
            subbar,
            scope_buttons,
            ask_hint_label,
            answer_revealer,
            answer_card,
            answer_title,
            answer_spinner,
            answer_meta,
            answer_body,
            answer_scroller,
            answer_label,
            copy_content,
            copy_button,
            follow_button,
            answer_hint,
            scroller,
            results_box,
            footer,
            footer_label,
            mode: RefCell::new(MODE_SEARCH),
            scope: RefCell::new("all"),
            rows: RefCell::new(Vec::new()),
            results: RefCell::new(Vec::new()),
            accumulated: RefCell::new(Vec::new()),
            ask_row_first: Cell::new(false),
            selected: Cell::new(-1),
            selection_is_manual: Cell::new(false),
            requested_height: Cell::new(COLLAPSED_HEIGHT),
            closing: Cell::new(false),
            menu_open: Cell::new(false),
            menu_popover: RefCell::new(None),
            measuring: Cell::new(false),
            answer_waiting: Cell::new(false),
            ask_busy: Cell::new(false),
            ask_generation: Cell::new(0),
            ask_cancel: RefCell::new(None),
            ask_history: RefCell::new(Vec::new()),
            activation_pending: Cell::new(false),
            interaction_generation: Cell::new(0),
            generation: Rc::new(Cell::new(0)),
            debounce: RefCell::new(None),
            poll: RefCell::new(None),
            ask_poll: RefCell::new(None),
            music_poll: RefCell::new(None),
            copy_reset: RefCell::new(None),
        }
    }

    fn connect_signals(self: &Rc<Self>) {
        let current_backend = self.config.borrow().ask_backend.clone();
        let choices = gtk::Box::new(gtk::Orientation::Vertical, 2);
        choices.add_css_class("spotlight-menu");
        let mut agent_items = Vec::new();
        for &(backend, label) in ask::BACKEND_LABELS {
            let button = gtk::Button::new();
            button.add_css_class("flat");
            button.add_css_class("spotlight-menu-item");
            button.set_halign(gtk::Align::Fill);
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let check = gtk::Label::new(Some(if backend == current_backend { "✓" } else { "" }));
            check.add_css_class("spotlight-menu-check");
            check.set_xalign(0.5);
            let name_lbl = gtk::Label::new(Some(label));
            name_lbl.set_xalign(0.0);
            name_lbl.set_hexpand(true);
            row.append(&check);
            row.append(&name_lbl);
            button.set_child(Some(&row));
            if backend == current_backend {
                button.add_css_class("active");
            }
            let this = Rc::downgrade(self);
            button.connect_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    this.on_agent_selected(backend);
                }
            });
            choices.append(&button);
            agent_items.push((backend, button, check));
        }
        *self.agent_items.borrow_mut() = agent_items;
        self.agent_popover.set_child(Some(&choices));
        self.agent_popover.connect_closed({
            let entry = self.entry.clone();
            move |_| {
                entry.grab_focus_without_selecting();
            }
        });

        for (&mode, button) in &self.mode_buttons {
            let this = Rc::downgrade(self);
            button.connect_toggled(move |btn| {
                if btn.is_active() {
                    if let Some(this) = this.upgrade() {
                        if *this.mode.borrow() != mode {
                            this.set_mode(mode, true);
                        }
                    }
                }
            });
        }

        for (&scope, button) in &self.scope_buttons {
            let this = Rc::downgrade(self);
            button.connect_toggled(move |btn| {
                if btn.is_active() {
                    if let Some(this) = this.upgrade() {
                        this.on_scope_toggled(scope);
                    }
                }
            });
        }

        self.entry.connect_changed({
            let this = Rc::downgrade(self);
            move |_| {
                if let Some(this) = this.upgrade() {
                    this.on_entry_changed();
                }
            }
        });
        self.entry.connect_activate({
            let this = Rc::downgrade(self);
            move |_| {
                if let Some(this) = this.upgrade() {
                    if *this.mode.borrow() == MODE_ASK {
                        let text = this.entry.text().to_string();
                        this.submit_question(&text);
                    } else {
                        this.activate_selected();
                    }
                }
            }
        });

        self.copy_button.connect_clicked({
            let this = Rc::downgrade(self);
            move |_| {
                if let Some(this) = this.upgrade() {
                    this.on_copy_answer();
                }
            }
        });
        self.follow_button.connect_clicked({
            let this = Rc::downgrade(self);
            move |_| {
                if let Some(this) = this.upgrade() {
                    this.on_follow_up();
                }
            }
        });
        self.answer_revealer.connect_child_revealed_notify({
            let this = Rc::downgrade(self);
            move |rev| {
                if let Some(this) = this.upgrade() {
                    this.on_answer_animation_done(rev, true);
                }
            }
        });
        self.answer_body.connect_child_revealed_notify({
            let this = Rc::downgrade(self);
            move |rev| {
                if let Some(this) = this.upgrade() {
                    this.on_answer_animation_done(rev, false);
                }
            }
        });

        let key = gtk::EventControllerKey::new();
        key.set_propagation_phase(gtk::PropagationPhase::Capture);
        key.connect_key_pressed({
            let this = Rc::downgrade(self);
            move |_controller, keyval, _code, state| match this.upgrade() {
                Some(this) => this.on_key_pressed(keyval, state),
                None => gtk::glib::Propagation::Proceed,
            }
        });
        self.window.add_controller(key);

        self.window.connect_is_active_notify({
            let this = Rc::downgrade(self);
            move |_| {
                if let Some(this) = this.upgrade() {
                    if this.menu_open.get() || this.agent_popover.is_visible() {
                        return;
                    }
                    if !this.window.is_active() && !this.closing.get() {
                        this.dismiss();
                    }
                }
            }
        });
    }

    fn present_search(self: &Rc<Self>, query: &str) {
        self.closing.set(false);
        self.set_mode(MODE_SEARCH, false);
        *self.scope.borrow_mut() = "all";
        if let Some(btn) = self.scope_buttons.get("all") {
            btn.set_active(true);
        }
        self.window.present();

        if let Some(app) = self.window.application() {
            if let Some(conn) = app.dbus_connection() {
                let _ = conn.emit_signal(
                    None,
                    "/org/nixos/Spotlight",
                    "org.nixos.Spotlight",
                    "Present",
                    None,
                );
            }
        }
        self.entry.grab_focus();

        if self.entry.text().as_str() != query {
            self.entry.set_text(query);
        } else {
            self.start_search(query);
        }
    }

    fn dismiss(&self) {
        if self.closing.get() {
            return;
        }
        self.closing.set(true);
        self.cancel_ask();
        self.ask_history.borrow_mut().clear();
        self.cancel_search();
        if let Some(id) = self.music_poll.borrow_mut().take() {
            remove_source_safely(id);
        }
        self.activation_pending.set(false);
        self.spinner.stop();
        self.window.set_visible(false);
        self.set_mode_no_refresh(MODE_SEARCH);
        self.clear_results(false);

        let quit_if_stale = Rc::clone(&self.quit_if_stale);
        glib::idle_add_local_once(move || quit_if_stale());
    }

    fn cancel_search(&self) {
        if let Some(id) = self.debounce.borrow_mut().take() {
            remove_source_safely(id);
        }
        if let Some(id) = self.poll.borrow_mut().take() {
            remove_source_safely(id);
        }
        self.generation.set(self.generation.get() + 1);
    }

    fn cancel_ask(&self) {
        self.ask_generation.set(self.ask_generation.get() + 1);
        self.ask_busy.set(false);
        if let Some(flag) = self.ask_cancel.borrow_mut().take() {
            flag.store(true, Ordering::Relaxed);
        }
        if let Some(id) = self.ask_poll.borrow_mut().take() {
            remove_source_safely(id);
        }
    }

    fn on_scope_toggled(self: &Rc<Self>, scope: &'static str) {
        *self.scope.borrow_mut() = scope;
        if *self.mode.borrow() != MODE_SEARCH {
            self.set_mode(MODE_SEARCH, true);
            return;
        }
        self.cancel_search();
        self.clear_results(true);
        self.on_entry_changed();
        self.entry.grab_focus();
    }

    fn on_agent_selected(self: &Rc<Self>, backend: &str) {
        self.agent_popover.popdown();
        let current = self.config.borrow().ask_backend.clone();
        if backend == current {
            self.agent_button.set_label(ask::backend_label(backend));
            self.agent_button
                .set_tooltip_text(Some("質問に答える AI を選択 (Ctrl+,)"));
            return;
        }
        if let Err(err) = ask::save_ask_backend(backend) {
            self.agent_button.set_label("AI の選択を保存できません");
            self.agent_button.set_tooltip_text(Some(&err));
            return;
        }
        self.config.borrow_mut().ask_backend = backend.to_string();
        self.cancel_ask();
        self.ask_history.borrow_mut().clear();
        self.answer_waiting.set(false);
        self.answer_spinner.stop();
        self.hide_instantly(&self.answer_body);
        self.hide_instantly(&self.answer_revealer);
        self.answer_label.set_label("");
        self.agent_button.set_label(ask::backend_label(backend));
        self.agent_button
            .set_tooltip_text(Some("質問に答える AI を選択 (Ctrl+,)"));
        for &(item_backend, ref btn, ref check) in self.agent_items.borrow().iter() {
            let active = item_backend == backend;
            check.set_label(if active { "✓" } else { "" });
            if active {
                btn.add_css_class("active");
            } else {
                btn.remove_css_class("active");
            }
        }
        self.ask_hint_label
            .set_label(&format!("{} に質問", ask::backend_label(backend)));
        self.sync_header_has_body();
        self.update_placeholder();
        if *self.mode.borrow() == MODE_SEARCH {
            self.on_entry_changed();
        } else {
            self.fit_answer();
        }
        self.entry.grab_focus_without_selecting();
    }

    fn on_entry_changed(self: &Rc<Self>) {
        if *self.mode.borrow() == MODE_ASK {
            self.on_ask_entry_changed();
            return;
        }

        self.cancel_search();
        self.clear_results(true);
        let query = self.entry.text().trim().to_string();
        if query.is_empty() {
            self.spinner.stop();
            self.start_search("");
            return;
        }

        self.spinner.start();
        let this = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(
            std::time::Duration::from_millis(DEBOUNCE_MS),
            move || {
                if let Some(this) = this.upgrade() {
                    *this.debounce.borrow_mut() = None;
                    let text = this.entry.text().trim().to_string();
                    this.clear_results(true);
                    this.start_search(&text);
                }
            },
        );
        if let Some(old) = self.debounce.borrow_mut().replace(id) {
            remove_source_safely(old);
        }
    }

    /// 並列ストリーミング検索。供給源ごとにスレッドを走らせ、届いた順に UI を更新する。
    fn start_search(self: &Rc<Self>, query: &str) {
        let scope = *self.scope.borrow();
        let query_trimmed = query.trim().to_string();
        self.accumulated.borrow_mut().clear();

        // 空入力: 区分に応じた履歴・一覧。
        if query_trimmed.is_empty() {
            let mut results = Vec::new();
            let limit = self.config.borrow().max_per_category;
            match scope {
                "app" => {
                    results.extend(providers::search_apps(&self.apps_cache, ALL_APPS_QUERY));
                }
                "action" => {
                    results.extend(providers::search_actions(&[]));
                }
                "music" => {
                    self.spinner.start();
                    self.generation.set(self.generation.get() + 1);
                    let generation = self.generation.get();
                    let (tx, rx) = std::sync::mpsc::channel::<(u64, Vec<Result>)>();
                    let tx_p = tx.clone();
                    std::thread::spawn(move || {
                        let _ = tx.send((generation, music_tracks("")));
                    });
                    std::thread::spawn(move || {
                        let _ = tx_p.send((generation, music_playlists("")));
                    });
                    self.start_search_poll(generation, rx);
                    return;
                }
                _ => {
                    if in_scope("recent-app", scope) {
                        results.extend(recent::search_recent_apps(limit));
                    }
                    if in_scope("recent-file", scope) {
                        results.extend(recent::search_recent_files(limit));
                    }
                }
            }
            self.spinner.stop();
            self.ask_row_first.set(false);
            if results.is_empty() {
                self.show_empty_state();
            } else {
                self.accumulated.replace(results);
                self.render_accumulated();
            }
            return;
        }

        // `>` コマンド実行。他の供給源は呼ばない。
        if query_trimmed.starts_with(providers::COMMAND_PREFIX) {
            self.spinner.stop();
            self.ask_row_first.set(false);
            let results = providers::search_command(&query_trimmed);
            if results.is_empty() {
                self.show_empty_state();
            } else {
                self.accumulated.replace(results);
                self.render_accumulated();
            }
            return;
        }

        self.generation.set(self.generation.get() + 1);
        let generation = self.generation.get();
        let ask_backend = self.config.borrow().ask_backend.clone();
        let ask_row_first = ask::looks_like_question(&query_trimmed);
        self.ask_row_first.set(ask_row_first);

        // 「✦ 質問する」行は即座に積む。
        self.accumulated
            .borrow_mut()
            .push(ask_row(&query_trimmed, &ask_backend));

        let terms: Vec<String> = query_trimmed
            .split_whitespace()
            .map(ToString::to_string)
            .collect();

        // 高速なローカル供給源 (アプリ・アクション) はその場で即時反映。
        if in_scope("app", scope) {
            self.accumulated
                .borrow_mut()
                .extend(providers::search_apps(&self.apps_cache, &query_trimmed));
        }
        if in_scope("action", scope) {
            self.accumulated
                .borrow_mut()
                .extend(providers::search_actions(&terms));
        }
        self.render_accumulated();

        // D-Bus / Music / Web は供給源ごとに並列スレッドで流し込む。
        let (tx, rx) = std::sync::mpsc::channel::<(u64, Vec<Result>)>();
        let mut spawned = false;

        if in_scope("music-track", scope) {
            spawned = true;
            let tx = tx.clone();
            let q = query_trimmed.clone();
            std::thread::spawn(move || {
                let res = music_tracks(&q);
                if !res.is_empty() {
                    let _ = tx.send((generation, res));
                }
            });
        }
        if in_scope("music-playlist", scope) {
            spawned = true;
            let tx = tx.clone();
            let q = query_trimmed.clone();
            std::thread::spawn(move || {
                let res = music_playlists(&q);
                if !res.is_empty() {
                    let _ = tx.send((generation, res));
                }
            });
        }
        if in_scope("file", scope)
            && !self
                .shell_providers
                .iter()
                .any(|p| p.desktop_id == "org.gnome.Nautilus.desktop")
        {
            spawned = true;
            let tx = tx.clone();
            let q = query_trimmed.clone();
            let terms = terms.clone();
            let limit = self.config.borrow().max_per_category;
            std::thread::spawn(move || {
                let res = files::search_files(&q, &terms, limit);
                if !res.is_empty() {
                    let _ = tx.send((generation, res));
                }
            });
        }
        for info in self.shell_providers.iter() {
            if !in_scope(providers::provider_category_of(info), scope) {
                continue;
            }
            spawned = true;
            let tx = tx.clone();
            let info = info.clone();
            let terms = terms.clone();
            std::thread::spawn(move || {
                let res = providers::shell_search(&info, &terms);
                if !res.is_empty() {
                    let _ = tx.send((generation, res));
                }
            });
        }
        if in_scope("web", scope) {
            spawned = true;
            let tx = tx.clone();
            let q = query_trimmed.clone();
            std::thread::spawn(move || {
                let res = web::search_web(&q);
                if !res.is_empty() {
                    let _ = tx.send((generation, res));
                }
            });
        }
        drop(tx);

        if spawned {
            self.start_search_poll(generation, rx);
        } else {
            self.spinner.stop();
        }
    }

    fn start_search_poll(
        self: &Rc<Self>,
        generation: u64,
        rx: std::sync::mpsc::Receiver<(u64, Vec<Result>)>,
    ) {
        let this = Rc::downgrade(self);
        let poll = glib::timeout_add_local(std::time::Duration::from_millis(30), move || {
            let Some(this) = this.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if this.generation.get() != generation {
                *this.poll.borrow_mut() = None;
                return glib::ControlFlow::Break;
            }
            let mut updated = false;
            loop {
                match rx.try_recv() {
                    Ok((res_gen, batch)) => {
                        if res_gen == generation && !batch.is_empty() {
                            this.accumulated.borrow_mut().extend(batch);
                            updated = true;
                        }
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        if updated {
                            this.render_accumulated();
                        }
                        return glib::ControlFlow::Continue;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        *this.poll.borrow_mut() = None;
                        if updated {
                            this.render_accumulated();
                        }
                        this.spinner.stop();
                        if this.rows.borrow().is_empty() {
                            this.show_empty_state();
                        }
                        return glib::ControlFlow::Break;
                    }
                }
            }
        });
        if let Some(old) = self.poll.borrow_mut().replace(poll) {
            remove_source_safely(old);
        }
    }

    fn sync_header_has_body(&self) {
        let has_body = self.scroller.is_visible() || self.answer_revealer.reveals_child();
        if has_body {
            self.header_box.add_css_class("has-body");
        } else {
            self.header_box.remove_css_class("has-body");
        }
    }

    fn clear_results(&self, keep_revealed: bool) {
        self.interaction_generation
            .set(self.interaction_generation.get() + 1);
        for row in self.rows.borrow().iter() {
            row.stop_artwork();
        }
        while let Some(child) = self.results_box.first_child() {
            self.results_box.remove(&child);
        }
        self.rows.borrow_mut().clear();
        self.results.borrow_mut().clear();
        self.selected.set(-1);
        self.selection_is_manual.set(false);

        if !keep_revealed {
            self.scroller.set_visible(false);
            self.footer.set_visible(false);
            self.search_box.remove_css_class("has-results");
            self.sync_header_has_body();

            let (width, _) = self.window.default_size();
            let w = if width > 0 {
                width
            } else {
                self.config.borrow().window_width
            };
            self.window.set_default_size(w, COLLAPSED_HEIGHT);
            self.requested_height.set(COLLAPSED_HEIGHT);
        }
    }

    fn show_empty_state(&self) {
        self.clear_results(true);
        let scope = *self.scope.borrow();
        let message = if self.entry.text().trim().is_empty() {
            match scope {
                "setting" => "設定名を入力してください",
                "web" => "検索する言葉を入力してください",
                "file" => "ファイル名を入力して検索",
                _ => "アプリやファイルの名前を入力してください",
            }
        } else {
            "結果が見つかりません"
        };
        let label = gtk::Label::new(Some(message));
        label.add_css_class("spotlight-status");
        self.results_box.append(&label);
        self.scroller.set_visible(true);
        self.footer.set_visible(false);
        self.search_box.add_css_class("has-results");
        self.sync_header_has_body();
        self.fit_to_results();
    }

    /// 届いた結果群を区分順に並べ直して描画する (手動選択中の行は追従)。
    fn render_accumulated(self: &Rc<Self>) {
        let manual = self.selection_is_manual.get();
        let prev_key = if manual {
            let idx = self.selected.get();
            if idx >= 0 {
                self.results.borrow().get(idx as usize).map(row_key)
            } else {
                None
            }
        } else {
            None
        };

        let mut results = self.accumulated.borrow().clone();
        if results.is_empty() {
            return;
        }
        let ask_row_first = self.ask_row_first.get();
        results.sort_by(|a, b| {
            section_rank(&a.category, ask_row_first)
                .cmp(&section_rank(&b.category, ask_row_first))
                .then_with(|| a.rank.cmp(&b.rank))
                .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
        });

        let max_per_category = self.config.borrow().max_per_category;

        let mut grouped: Vec<(String, Vec<Result>)> = Vec::new();
        for result in results {
            if let Some((_, items)) = grouped.iter_mut().find(|(cat, _)| *cat == result.category) {
                if result.unlimited || items.len() < max_per_category {
                    items.push(result);
                }
            } else {
                let cat = result.category.clone();
                grouped.push((cat, vec![result]));
            }
        }

        for row in self.rows.borrow().iter() {
            row.stop_artwork();
        }
        while let Some(child) = self.results_box.first_child() {
            self.results_box.remove(&child);
        }
        self.rows.borrow_mut().clear();

        let mut kept: Vec<Result> = Vec::new();
        for (category, items) in grouped {
            if items.is_empty() {
                continue;
            }
            let section = gtk::Box::new(gtk::Orientation::Vertical, 1);
            let mut heading_text = if category == ASK_CATEGORY {
                ASK_SECTION_TITLE.to_string()
            } else if !items[0].label.is_empty() {
                items[0].label.clone()
            } else {
                category_label(&category)
            };
            if items[0].unlimited {
                heading_text = format!("{heading_text}   {} 件", items.len());
            }
            let heading = gtk::Label::new(Some(&heading_text));
            heading.set_xalign(0.0);
            heading.add_css_class("spotlight-section");
            section.append(&heading);

            for result in items {
                let row_index = kept.len() as i32;
                let row = Row::new(&result);

                // 左クリックで開く
                let click = gtk::GestureClick::new();
                let this = Rc::downgrade(self);
                click.connect_released(move |_, _, _, _| {
                    if let Some(this) = this.upgrade() {
                        this.selection_is_manual.set(true);
                        this.set_selection(row_index);
                        this.activate_selected();
                    }
                });
                row.widget.add_controller(click);

                // 右クリックでコンテキストメニュー
                let secondary = gtk::GestureClick::new();
                secondary.set_button(gtk::gdk::BUTTON_SECONDARY);
                let this = Rc::downgrade(self);
                secondary.connect_pressed(move |_, _, x, y| {
                    if let Some(this) = this.upgrade() {
                        this.selection_is_manual.set(true);
                        this.set_selection(row_index);
                        this.show_context_menu(row_index, x, y);
                    }
                });
                row.widget.add_controller(secondary);

                section.append(&row.widget);
                self.rows.borrow_mut().push(row);
                kept.push(result);
            }
            self.results_box.append(&section);
        }

        let restored = prev_key.and_then(|key| {
            kept.iter()
                .position(|r| row_key(r) == key)
                .map(|i| i as i32)
        });
        self.results.replace(kept);
        self.selected.set(-1);

        if let Some(idx) = restored {
            self.set_selection(idx);
        } else if !self.rows.borrow().is_empty() {
            self.set_selection(0);
        }

        self.scroller.set_visible(true);
        self.footer.set_visible(true);
        self.search_box.add_css_class("has-results");
        self.sync_header_has_body();
        self.update_footer();
        self.fit_to_results();
    }

    fn update_footer(&self) {
        let count = self
            .results
            .borrow()
            .iter()
            .filter(|r| r.category != ASK_CATEGORY)
            .count();
        if count > 0 {
            self.footer_label.set_label(&format!("{count} 件"));
        } else {
            self.footer_label.set_label("");
        }
    }

    fn fit_to_results(&self) {
        let (_, natural, _, _) = self.window.measure(gtk::Orientation::Vertical, -1);
        let max_height = self.config.borrow().results_max_height;
        let height = natural.min(max_height);
        if height <= self.requested_height.get() {
            return;
        }
        self.requested_height.set(height);
        let (width, _) = self.window.default_size();
        let w = if width > 0 {
            width
        } else {
            self.config.borrow().window_width
        };
        self.window.set_default_size(w, height);
    }

    fn set_selection(&self, index: i32) {
        let rows = self.rows.borrow();
        let count = rows.len() as i32;
        if count == 0 {
            self.selected.set(-1);
            return;
        }
        let next = index.clamp(0, count - 1);
        let prev = self.selected.get();
        if prev >= 0 && prev < count {
            rows[prev as usize].set_selected(false);
        }
        self.selected.set(next);
        let row = &rows[next as usize];
        row.set_selected(true);

        let adj = self.scroller.vadjustment();
        if let Some(rect) = row.widget.compute_bounds(&self.results_box) {
            let top = rect.y() as f64;
            let bottom = top + rect.height() as f64;
            let view_top = adj.value();
            let view_bottom = view_top + adj.page_size();
            if top < view_top {
                adj.set_value(top);
            } else if bottom > view_bottom {
                adj.set_value(bottom - adj.page_size());
            }
        }
    }

    fn move_selection(&self, delta: i32) {
        let count = self.rows.borrow().len() as i32;
        if count == 0 {
            return;
        }
        self.selection_is_manual.set(true);
        let current = self.selected.get();
        if current < 0 {
            self.set_selection(0);
        } else {
            self.set_selection(current + delta);
        }
    }

    // ---- 右クリックメニュー ------------------------------------------------

    fn show_context_menu(self: &Rc<Self>, row_index: i32, x: f64, y: f64) {
        if row_index < 0 {
            return;
        }
        let Some(result) = self.results.borrow().get(row_index as usize).cloned() else {
            return;
        };
        if result.category == ASK_CATEGORY {
            return;
        }
        let actions = providers::actions_for(&result);
        if actions.is_empty() {
            return;
        }
        let Some(row_widget) = self
            .rows
            .borrow()
            .get(row_index as usize)
            .map(|r| r.widget.clone())
        else {
            return;
        };

        // 既に開いていれば閉じる
        if let Some(old) = self.menu_popover.borrow_mut().take() {
            old.popdown();
            old.unparent();
        }

        let box_ = gtk::Box::new(gtk::Orientation::Vertical, 2);
        box_.add_css_class("spotlight-menu");

        let popover = gtk::Popover::new();
        popover.add_css_class("spotlight-popover");
        popover.set_child(Some(&box_));
        popover.set_parent(&row_widget);
        popover.set_has_arrow(false);
        popover.set_halign(gtk::Align::Start);

        for action in actions {
            let button = gtk::Button::with_label(&action.label);
            button.add_css_class("flat");
            button.add_css_class("spotlight-menu-item");
            button.set_halign(gtk::Align::Fill);
            if let Some(lbl) = button.child().and_then(|c| c.downcast::<gtk::Label>().ok()) {
                lbl.set_xalign(0.0);
            }
            let this = Rc::downgrade(self);
            let popover_clone = popover.clone();
            let action = Rc::new(action);
            button.connect_clicked(move |_| {
                popover_clone.popdown();
                if let Some(this) = this.upgrade() {
                    this.run_action(&action);
                }
            });
            box_.append(&button);
        }

        popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));

        self.menu_open.set(true);
        *self.menu_popover.borrow_mut() = Some(popover.clone());

        let this = Rc::downgrade(self);
        popover.connect_closed(move |pop| {
            if let Some(this) = this.upgrade() {
                this.menu_open.set(false);
                *this.menu_popover.borrow_mut() = None;
            }
            pop.unparent();
        });

        popover.popup();
    }

    fn run_action(&self, action: &providers::Action) {
        if let Err(error) = (action.run)() {
            self.footer_label
                .set_label(&format!("実行できませんでした: {error}"));
            return;
        }
        if action.closes_window {
            self.dismiss();
        }
    }

    // ---- 行の実行 ---------------------------------------------------------

    fn activate_selected(self: &Rc<Self>) {
        let index = self.selected.get();
        if index < 0 {
            return;
        }
        let Some(result) = self.results.borrow().get(index as usize).cloned() else {
            return;
        };
        let closes = result.closes_window;
        match &result.payload {
            Payload::App(id) => {
                if let Err(error) = providers::launch_app(id) {
                    self.footer_label
                        .set_label(&format!("開けませんでした: {error}"));
                    return;
                }
            }
            Payload::Uri(uri) | Payload::Web(uri) => {
                if let Err(error) = providers::launch_uri(uri) {
                    self.footer_label
                        .set_label(&format!("開けませんでした: {error}"));
                    return;
                }
            }
            Payload::Command { argv, runnable } => {
                if let Err(error) = providers::activate_command(argv, *runnable) {
                    self.footer_label
                        .set_label(&format!("開けませんでした: {error}"));
                    return;
                }
            }
            Payload::SettingsPanel(panel) => {
                let command = std::env::var("NIXOS_SYSTEM_SETTINGS")
                    .unwrap_or_else(|_| "nixos-system-settings".to_string());
                let mut cmd = std::process::Command::new(command);
                cmd.arg("--panel").arg(panel);
                providers::apply_activation_env(&mut cmd);
                if let Err(error) = cmd.spawn() {
                    self.footer_label
                        .set_label(&format!("開けませんでした: {error}"));
                    return;
                }
            }
            Payload::DesktopApp(id) => {
                if let Err(error) = providers::launch_about_or_settings(id) {
                    self.footer_label
                        .set_label(&format!("開けませんでした: {error}"));
                    return;
                }
            }
            Payload::Music(payload) => {
                if self.activation_pending.get() {
                    return;
                }
                self.activation_pending.set(true);
                let interaction_gen = self.interaction_generation.get();
                self.footer_label.set_label("Music に送信しています…");

                let client = Arc::clone(music_client());
                let payload = payload.clone();
                let title = result.title.clone();
                let (tx, rx) = std::sync::mpsc::channel::<std::result::Result<(), String>>();
                std::thread::spawn(move || {
                    let res = if payload.get("kind").and_then(|v| v.as_str())
                        == Some("music-control")
                    {
                        client.control(
                            payload
                                .get("command")
                                .and_then(|v| v.as_str())
                                .unwrap_or_default(),
                        )
                    } else {
                        client.activate(&payload)
                    };
                    let _ = tx.send(res.map_err(|e| e.to_string()));
                });

                let this = Rc::downgrade(self);
                let poll = glib::timeout_add_local(std::time::Duration::from_millis(50), move || {
                    let Some(this) = this.upgrade() else {
                        return glib::ControlFlow::Break;
                    };
                    match rx.try_recv() {
                        Ok(res) => {
                            *this.music_poll.borrow_mut() = None;
                            this.activation_pending.set(false);
                            if interaction_gen != this.interaction_generation.get()
                                || this.closing.get()
                            {
                                return glib::ControlFlow::Break;
                            }
                            match res {
                                Err(err) => {
                                    this.footer_label
                                        .set_label(&format!("再生操作ができませんでした: {err}"));
                                }
                                Ok(()) if closes => this.dismiss(),
                                Ok(()) => {
                                    this.footer_label
                                        .set_label(&format!("{title} を実行しました"));
                                }
                            }
                            glib::ControlFlow::Break
                        }
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            *this.music_poll.borrow_mut() = None;
                            this.activation_pending.set(false);
                            glib::ControlFlow::Break
                        }
                        Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                    }
                });
                if let Some(old) = self.music_poll.borrow_mut().replace(poll) {
                    remove_source_safely(old);
                }
                return;
            }
            Payload::Ask(question) => {
                self.ask_from_search(question);
                return;
            }
            Payload::Shell { .. } => {
                if let Err(error) = providers::shell_activate(&result.payload) {
                    self.footer_label
                        .set_label(&format!("開けませんでした: {error}"));
                    return;
                }
            }
        }
        if closes {
            self.dismiss();
        }
    }

    // ---- 質問 (✦) ---------------------------------------------------------

    fn set_mode_no_refresh(&self, mode: &'static str) {
        if *self.mode.borrow() == mode {
            return;
        }
        *self.mode.borrow_mut() = mode;
        if let Some(btn) = self.mode_buttons.get(mode) {
            if !btn.is_active() {
                btn.set_active(true);
            }
        }
        self.lead.set_visible_child_name(mode);
        self.subbar.set_visible_child_name(mode);
        if mode == MODE_ASK {
            self.search_box.add_css_class("asking");
        } else {
            self.search_box.remove_css_class("asking");
        }
        self.cancel_search();
        if let Some(id) = self.music_poll.borrow_mut().take() {
            remove_source_safely(id);
        }
        self.activation_pending.set(false);
        self.spinner.stop();

        if mode == MODE_ASK {
            self.clear_results(false);
        } else {
            self.cancel_ask();
            self.ask_history.borrow_mut().clear();
            self.answer_waiting.set(false);
            self.hide_instantly(&self.answer_body);
            self.hide_instantly(&self.answer_revealer);
            self.clear_results(false);
        }
        self.sync_header_has_body();
        self.update_placeholder();
    }

    fn set_mode(self: &Rc<Self>, mode: &'static str, refresh: bool) {
        if *self.mode.borrow() == mode {
            return;
        }
        self.set_mode_no_refresh(mode);
        if mode == MODE_SEARCH && refresh {
            self.on_entry_changed();
        }
        if refresh {
            self.entry.grab_focus_without_selecting();
        }
    }

    fn update_placeholder(&self) {
        let text = if *self.mode.borrow() == MODE_SEARCH {
            SEARCH_PLACEHOLDER
        } else if !self.ask_history.borrow().is_empty() {
            "続けて質問…"
        } else {
            "何でも質問してください"
        };
        self.entry.set_placeholder_text(Some(text));
    }

    fn ask_from_search(self: &Rc<Self>, question: &str) {
        self.set_mode(MODE_ASK, true);
        if self.entry.text().trim() != question {
            self.entry.set_text(question);
            self.entry.set_position(-1);
        }
        self.submit_question(question);
    }

    fn submit_question(self: &Rc<Self>, text: &str) {
        let question = text.trim().to_string();
        if question.is_empty() {
            return;
        }
        self.cancel_ask();
        let gen = self.ask_generation.get();
        let cancel_flag = Arc::new(AtomicBool::new(false));
        *self.ask_cancel.borrow_mut() = Some(Arc::clone(&cancel_flag));
        self.ask_busy.set(true);
        self.show_thinking();

        let history = self.ask_history.borrow().clone();
        let timeout = std::time::Duration::from_secs(self.config.borrow().ask_timeout);
        let (tx, rx) = std::sync::mpsc::channel::<(u64, String, String, String)>();
        std::thread::spawn(move || {
            let (backend, command, model) = ask::config_ask();
            let (answer, error) = ask::ask_with_cancel(
                &command,
                &model,
                &backend,
                &history,
                &question,
                timeout,
                cancel_flag,
            );
            let _ = tx.send((gen, question, answer, error));
        });

        let this = Rc::downgrade(self);
        let poll = glib::timeout_add_local(std::time::Duration::from_millis(80), move || {
            let Some(this) = this.upgrade() else {
                return glib::ControlFlow::Break;
            };
            match rx.try_recv() {
                Ok((result_gen, question, answer, error)) => {
                    *this.ask_poll.borrow_mut() = None;
                    if result_gen == this.ask_generation.get()
                        && *this.mode.borrow() == MODE_ASK
                    {
                        this.ask_busy.set(false);
                        if error.is_empty() && !answer.is_empty() {
                            this.ask_history
                                .borrow_mut()
                                .push((question, answer.clone()));
                        }
                        this.show_answer_result(&answer, &error);
                    }
                    glib::ControlFlow::Break
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    *this.ask_poll.borrow_mut() = None;
                    this.ask_busy.set(false);
                    glib::ControlFlow::Break
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    if this.ask_generation.get() != gen {
                        *this.ask_poll.borrow_mut() = None;
                        glib::ControlFlow::Break
                    } else {
                        glib::ControlFlow::Continue
                    }
                }
            }
        });
        if let Some(old) = self.ask_poll.borrow_mut().replace(poll) {
            remove_source_safely(old);
        }
    }

    fn on_ask_entry_changed(&self) {
        if !self.ask_busy.get() {
            return;
        }
        self.cancel_ask();
        let last_answer = self
            .ask_history
            .borrow()
            .last()
            .map(|(_, ans)| ans.clone());
        if let Some(answer) = last_answer {
            self.show_answer_result(&answer, "");
        } else {
            self.answer_waiting.set(false);
            self.answer_spinner.stop();
            self.answer_revealer.set_reveal_child(false);
            self.sync_header_has_body();
        }
    }

    fn show_thinking(&self) {
        self.answer_waiting.set(false);
        self.answer_card.remove_css_class("failed");
        self.answer_card.add_css_class("thinking");
        self.answer_title.set_label("考えています…");
        self.answer_spinner.set_visible(true);
        self.answer_spinner.start();
        let turn = self.ask_history.borrow().len() + 1;
        self.answer_meta
            .set_label(&if turn > 1 { format!("{turn} 往復目") } else { String::new() });

        if !self.answer_revealer.is_child_revealed() {
            self.hide_instantly(&self.answer_body);
        } else if self.answer_body.reveals_child() {
            self.answer_body.set_reveal_child(false);
        }

        if !self.answer_revealer.reveals_child() {
            self.reveal_growing(&self.answer_revealer);
        }
        self.sync_header_has_body();
    }

    fn show_answer_result(&self, answer: &str, error: &str) {
        self.answer_spinner.stop();
        self.answer_spinner.set_visible(false);
        self.answer_card.remove_css_class("thinking");
        if !error.is_empty() {
            self.answer_card.add_css_class("failed");
            self.answer_title.set_label("答えられませんでした");
            self.answer_label.set_label(error);
            self.follow_button.set_visible(false);
            self.answer_hint.set_label("↩ もう一度送信   esc 閉じる");
        } else {
            self.answer_card.remove_css_class("failed");
            self.answer_title.set_label("回答");
            self.answer_label.set_label(&ask::tidy_answer(answer));
            self.follow_button.set_visible(true);
            self.answer_hint.set_label("esc 閉じる");
        }
        let turn = self.ask_history.borrow().len();
        self.answer_meta
            .set_label(&if turn > 1 { format!("{turn} 往復目") } else { String::new() });
        self.reset_copy_button();
        self.answer_scroller.vadjustment().set_value(0.0);
        self.update_placeholder();
        self.expand_answer();
    }

    fn expand_answer(&self) {
        if self.answer_revealer.reveals_child() && !self.answer_revealer.is_child_revealed() {
            self.answer_waiting.set(true);
            return;
        }
        self.answer_waiting.set(false);
        if self.answer_body.reveals_child() {
            self.fit_answer();
            return;
        }
        self.reveal_growing(&self.answer_body);
    }

    fn close_answer(&self) {
        self.cancel_ask();
        self.ask_history.borrow_mut().clear();
        self.answer_waiting.set(false);
        self.answer_spinner.stop();
        self.answer_revealer.set_reveal_child(false);
        self.sync_header_has_body();
        self.entry.set_text("");
        self.update_placeholder();
    }

    fn on_copy_answer(self: &Rc<Self>) {
        let text = self.answer_label.label().to_string();
        if text.is_empty() {
            return;
        }
        self.window.clipboard().set_text(&text);
        self.copy_content.set_icon_name("object-select-symbolic");
        self.copy_content.set_label("コピーしました");
        if let Some(old) = self.copy_reset.borrow_mut().take() {
            remove_source_safely(old);
        }
        let this = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(std::time::Duration::from_millis(1500), move || {
            if let Some(this) = this.upgrade() {
                *this.copy_reset.borrow_mut() = None;
                this.reset_copy_button();
            }
        });
        *self.copy_reset.borrow_mut() = Some(id);
    }

    fn reset_copy_button(&self) {
        if let Some(old) = self.copy_reset.borrow_mut().take() {
            remove_source_safely(old);
        }
        self.copy_content.set_icon_name("edit-copy-symbolic");
        self.copy_content.set_label("コピー");
    }

    fn on_follow_up(&self) {
        self.entry.set_text("");
        self.update_placeholder();
        self.entry.grab_focus_without_selecting();
    }

    fn reveal_growing(&self, revealer: &gtk::Revealer) {
        let duration = revealer.transition_duration();
        self.measuring.set(true);
        revealer.set_transition_duration(0);
        revealer.set_reveal_child(true);
        let height = self.settled_height();
        revealer.set_reveal_child(false);
        revealer.set_transition_duration(duration);
        self.measuring.set(false);

        self.request_height(height);
        revealer.set_reveal_child(true);
    }

    fn hide_instantly(&self, revealer: &gtk::Revealer) {
        if !revealer.reveals_child() && !revealer.is_child_revealed() {
            return;
        }
        let duration = revealer.transition_duration();
        self.measuring.set(true);
        revealer.set_transition_duration(0);
        revealer.set_reveal_child(false);
        revealer.set_transition_duration(duration);
        self.measuring.set(false);
    }

    fn on_answer_animation_done(&self, revealer: &gtk::Revealer, is_outer: bool) {
        if self.measuring.get() || *self.mode.borrow() != MODE_ASK || self.closing.get() {
            return;
        }
        if is_outer {
            if revealer.is_child_revealed() {
                if self.answer_waiting.get() {
                    self.expand_answer();
                    return;
                }
            } else {
                self.hide_instantly(&self.answer_body);
            }
        }
        self.fit_answer();
    }

    fn fit_answer(&self) {
        self.request_height(self.settled_height());
    }

    fn settled_height(&self) -> i32 {
        let Some(panel) = self.window.content() else {
            return COLLAPSED_HEIGHT;
        };
        let (window_min, window_natural, _, _) = self.window.measure(gtk::Orientation::Vertical, -1);
        let (_, panel_natural, _, _) = panel.measure(gtk::Orientation::Vertical, -1);
        let frame = if window_natural > window_min {
            (window_natural - panel_natural).max(0)
        } else {
            0
        };
        let border = if panel.height() > 0 {
            (self.window.height() - panel.height()).max(0)
        } else {
            0
        };
        let width = panel.width();
        let (_, natural, _, _) =
            panel.measure(gtk::Orientation::Vertical, if width > 0 { width } else { -1 });
        let height = natural + frame + border;
        height.clamp(COLLAPSED_HEIGHT, self.config.borrow().results_max_height)
    }

    fn request_height(&self, height: i32) {
        let (width, _) = self.window.default_size();
        let w = if width > 0 {
            width
        } else {
            self.config.borrow().window_width
        };
        self.window.set_default_size(w, height);
        self.requested_height.set(height);
    }

    // ---- キーボード -------------------------------------------------------

    fn on_key_pressed(
        self: &Rc<Self>,
        keyval: gtk::gdk::Key,
        state: gtk::gdk::ModifierType,
    ) -> gtk::glib::Propagation {
        use gtk::gdk::{Key, ModifierType};

        if keyval == Key::Menu
            || (keyval == Key::F10 && state.contains(ModifierType::SHIFT_MASK))
        {
            let idx = self.selected.get();
            if let Some((w, h)) = self
                .rows
                .borrow()
                .get(idx as usize)
                .map(|r| (r.widget.width() as f64 / 3.0, r.widget.height() as f64))
            {
                self.show_context_menu(idx, w, h);
            }
            return gtk::glib::Propagation::Stop;
        }

        if self.menu_open.get() || self.agent_popover.is_visible() {
            return gtk::glib::Propagation::Proceed;
        }

        if keyval == Key::comma && state.contains(ModifierType::CONTROL_MASK) {
            self.agent_button.popup();
            return gtk::glib::Propagation::Stop;
        }

        if matches!(keyval, Key::Tab | Key::ISO_Left_Tab | Key::KP_Tab)
            && !state.intersects(ModifierType::CONTROL_MASK | ModifierType::ALT_MASK)
        {
            let next = if *self.mode.borrow() == MODE_SEARCH {
                MODE_ASK
            } else {
                MODE_SEARCH
            };
            self.set_mode(next, true);
            return gtk::glib::Propagation::Stop;
        }

        if keyval == Key::Escape && self.answer_revealer.reveals_child() {
            self.close_answer();
            return gtk::glib::Propagation::Stop;
        }

        if *self.mode.borrow() == MODE_ASK
            && matches!(
                keyval,
                Key::Page_Down | Key::KP_Page_Down | Key::Page_Up | Key::KP_Page_Up
            )
        {
            let adj = self.answer_scroller.vadjustment();
            let mut step = adj.page_increment();
            if step <= 0.0 {
                step = adj.page_size();
            }
            if matches!(keyval, Key::Page_Up | Key::KP_Page_Up) {
                step = -step;
            }
            adj.set_value(adj.value() + step);
            return gtk::glib::Propagation::Stop;
        }

        if state.contains(ModifierType::CONTROL_MASK) {
            let key_num = keyval.into_glib();
            let key_1 = Key::_1.into_glib();
            if key_num >= key_1 && (key_num - key_1) < SCOPES.len() as u32 {
                let idx = (key_num - key_1) as usize;
                if let Some(btn) = self.scope_buttons.get(SCOPES[idx].0) {
                    btn.set_active(true);
                }
                return gtk::glib::Propagation::Stop;
            }
            if matches!(keyval, Key::Return | Key::KP_Enter) {
                let idx = self.selected.get();
                if idx >= 0 {
                    if let Some(result) = self.results.borrow().get(idx as usize).cloned() {
                        if let Some(action) = providers::actions_for(&result)
                            .into_iter()
                            .find(|a| a.label == "ファイルマネージャーで表示")
                        {
                            self.run_action(&action);
                        }
                    }
                }
                return gtk::glib::Propagation::Stop;
            }
            if keyval == Key::k {
                let idx = self.selected.get();
                if let Some((w, h)) = self
                    .rows
                    .borrow()
                    .get(idx as usize)
                    .map(|r| (r.widget.width() as f64 / 2.0, r.widget.height() as f64))
                {
                    self.show_context_menu(idx, w, h);
                }
                return gtk::glib::Propagation::Stop;
            }
            if keyval == Key::n {
                self.move_selection(1);
                return gtk::glib::Propagation::Stop;
            }
            if keyval == Key::p {
                self.move_selection(-1);
                return gtk::glib::Propagation::Stop;
            }
        }

        match keyval {
            Key::Escape => {
                if self.entry.text().is_empty() {
                    self.dismiss();
                } else {
                    self.entry.set_text("");
                }
                gtk::glib::Propagation::Stop
            }
            Key::Down | Key::KP_Down => {
                self.move_selection(1);
                gtk::glib::Propagation::Stop
            }
            Key::Up | Key::KP_Up => {
                self.move_selection(-1);
                gtk::glib::Propagation::Stop
            }
            Key::Page_Down | Key::KP_Page_Down => {
                self.move_selection(5);
                gtk::glib::Propagation::Stop
            }
            Key::Page_Up | Key::KP_Page_Up => {
                self.move_selection(-5);
                gtk::glib::Propagation::Stop
            }
            _ => gtk::glib::Propagation::Proceed,
        }
    }
}

fn ask_row(question: &str, backend: &str) -> Result {
    Result {
        category: ASK_CATEGORY.into(),
        label: ASK_SECTION_TITLE.into(),
        title: format!("「{question}」について質問する"),
        subtitle: format!("{} に質問   Tab で質問モード", ask::backend_label(backend)),
        gicon_str: None,
        gicon_variant: None,
        icon_name: "system-search-symbolic".into(),
        payload: Payload::Ask(question.to_string()),
        rank: 0,
        unlimited: false,
        closes_window: false,
        artwork: String::new(),
    }
}

fn music_tracks(query: &str) -> Vec<Result> {
    let terms: Vec<String> = query.split_whitespace().map(|s| s.to_string()).collect();
    let client = music_client();
    let Ok(tracks) = client.search_tracks(&terms, 24) else {
        return Vec::new();
    };
    tracks
        .into_iter()
        .enumerate()
        .map(|(index, track)| Result {
            category: "music-track".into(),
            label: category_label("music-track"),
            title: track
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            subtitle: track
                .get("subtitle")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            gicon_str: None,
            gicon_variant: None,
            icon_name: "audio-x-generic-symbolic".into(),
            payload: Payload::Music(
                serde_json::json!({"kind": "track", "track": track.get("track")}),
            ),
            rank: index as i32,
            unlimited: false,
            closes_window: true,
            artwork: track
                .get("artwork")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
        })
        .collect()
}

fn music_playlists(query: &str) -> Vec<Result> {
    let terms: Vec<String> = query.split_whitespace().map(|s| s.to_string()).collect();
    let client = music_client();
    let Ok(playlists) = client.search_playlists(&terms, 24) else {
        return Vec::new();
    };
    playlists
        .into_iter()
        .enumerate()
        .map(|(index, playlist)| Result {
            category: "music-playlist".into(),
            label: category_label("music-playlist"),
            title: playlist
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            subtitle: playlist
                .get("subtitle")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            gicon_str: None,
            gicon_variant: None,
            icon_name: "view-list-symbolic".into(),
            payload: Payload::Music(serde_json::json!({
                "kind": "playlist",
                "provider": playlist.get("provider"),
                "id": playlist.get("id"),
                "name": playlist.get("title"),
            })),
            rank: index as i32,
            unlimited: false,
            closes_window: true,
            artwork: playlist
                .get("artwork")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_filtering_matches_python() {
        assert!(in_scope("app", "all"));
        assert!(in_scope("recent-app", "app"));
        assert!(in_scope("recent-file", "file"));
        assert!(in_scope("music-track", "music"));
        assert!(in_scope("music-playlist", "music"));
        assert!(!in_scope("app", "file"));
        assert!(!in_scope("web", "app"));
    }

    #[test]
    fn ask_section_rank_respects_question_flag() {
        assert!(section_rank(ASK_CATEGORY, true) < section_rank("app", true));
        assert!(section_rank(ASK_CATEGORY, false) > section_rank("web", false));
    }

    #[test]
    fn ringo_style_priority_and_tokens_match_design_system() {
        assert_eq!(STYLE_PRIORITY, gtk::STYLE_PROVIDER_PRIORITY_USER + 1);
        assert_eq!(GLASS_PRIORITY, STYLE_PRIORITY + 1);
        assert_eq!(GLASS_LIGHT_RGB, (246, 246, 248));
        assert_eq!(GLASS_DARK_RGB, (38, 41, 49));

        assert!(STYLE_CSS.contains("window.spotlight-window.csd"));
        assert!(STYLE_CSS.contains("border-radius: 24px;"));
        assert!(STYLE_CSS.contains("@media (prefers-color-scheme: dark)"));
        assert!(STYLE_CSS.contains(".spotlight-agent-btn"));
        assert!(STYLE_CSS.contains(".spotlight-kbd"));
        assert!(STYLE_CSS.contains(".spotlight-popover"));
        assert!(STYLE_CSS.contains(".spotlight-ask-badge"));
    }
}
