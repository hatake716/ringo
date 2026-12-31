//! 専用設定画面: Spotify・YouTube Music の連携、音声再生、Cookie、アカウント同期設定。

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;

use adw::prelude::*;
use gtk::gio;
use gtk::glib;
use serde_json::{Map, Value};

use crate::browser_profiles::{discover_browser_options, friendly_cookies_label, BrowserOption};
use crate::common::home_dir;
use crate::context::AppContext;
use crate::pages::PageScaffold;
use crate::protocol::Response;
use crate::soloist_setup::{self, SetupHandle, SetupProgress};
use crate::widgets::{capsule_button, make_label, make_wrapped_label, page_title};
use crate::youtube_account;

const SPOTIFY_DASHBOARD_URL: &str = "https://developer.spotify.com/dashboard";
const SPOTIFY_SOLOIST_URL: &str = "https://developer.spotify.com/dashboard/soloist";
const YOUTUBE_API_CONSOLE_URL: &str =
    "https://console.cloud.google.com/apis/library/youtube.googleapis.com";
const GOOGLE_OAUTH_CREDS_URL: &str = "https://console.cloud.google.com/apis/credentials";

#[derive(Clone, Debug, Default)]
struct DaemonIntegrationSnapshot {
    daemon_online: bool,
    spotify_connected: bool,
    spotify_username: String,
    spotify_custom_client_id: String,
    spotify_using_default_client_id: bool,
    spotify_redirect_uri: String,
    spotify_oauth_in_progress: bool,
    soloist_enabled: bool,
    soloist_ready: bool,
    ytmusic_cookies_from: String,
}

fn make_card() -> gtk::Box {
    let card = gtk::Box::new(gtk::Orientation::Vertical, 16);
    card.add_css_class("music-settings-card");
    card
}

fn make_subblock() -> gtk::Box {
    let block = gtk::Box::new(gtk::Orientation::Vertical, 10);
    block.add_css_class("music-settings-subblock");
    block
}

fn make_badge() -> gtk::Label {
    let lbl = gtk::Label::new(Some("—"));
    lbl.add_css_class("music-settings-badge");
    lbl.set_valign(gtk::Align::Center);
    lbl
}

fn set_badge(lbl: &gtk::Label, text: &str, kind: &str) {
    lbl.set_text(text);
    for c in ["ok", "warn", "off"] {
        if c == kind {
            lbl.add_css_class(c);
        } else {
            lbl.remove_css_class(c);
        }
    }
}

fn make_status_row() -> (gtk::Box, gtk::Box, gtk::Label) {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.add_css_class("music-settings-status-row");
    let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    dot.add_css_class("music-settings-dot");
    dot.set_valign(gtk::Align::Center);
    dot.set_size_request(8, 8);
    let lbl = make_wrapped_label("", &["music-settings-status-text"], 0.0, 2);
    lbl.set_hexpand(true);
    row.append(&dot);
    row.append(&lbl);
    (row, dot, lbl)
}

fn set_dot(dot: &gtk::Box, kind: &str) {
    for c in ["ok", "warn", "off", "busy"] {
        if c == kind {
            dot.add_css_class(c);
        } else {
            dot.remove_css_class(c);
        }
    }
}

fn make_feature_chips(items: &[&str]) -> gtk::FlowBox {
    let flow = gtk::FlowBox::new();
    flow.add_css_class("music-settings-chips");
    flow.set_selection_mode(gtk::SelectionMode::None);
    flow.set_column_spacing(6);
    flow.set_row_spacing(6);
    flow.set_min_children_per_line(1);
    flow.set_max_children_per_line(8);
    for &item in items {
        let pill = gtk::Label::new(Some(item));
        pill.add_css_class("music-settings-chip");
        flow.append(&pill);
    }
    flow
}

fn make_feedback_label() -> gtk::Label {
    let lbl = make_wrapped_label("", &["music-settings-feedback"], 0.0, 4);
    lbl.set_visible(false);
    lbl
}

fn show_feedback(lbl: &gtk::Label, text: &str, kind: &str) {
    if text.trim().is_empty() {
        lbl.set_visible(false);
        return;
    }
    lbl.set_text(text);
    for c in ["ok", "warn", "err", "info"] {
        if c == kind {
            lbl.add_css_class(c);
        } else {
            lbl.remove_css_class(c);
        }
    }
    lbl.set_visible(true);
}

fn make_action_button(label: &str, style: &str) -> gtk::Button {
    let btn = gtk::Button::with_label(label);
    btn.add_css_class("music-settings-btn");
    match style {
        "primary" => btn.add_css_class("primary"),
        "danger" => btn.add_css_class("danger"),
        _ => btn.add_css_class("secondary"),
    }
    btn
}

fn make_entry(placeholder: &str) -> gtk::Entry {
    let e = gtk::Entry::new();
    e.add_css_class("music-settings-entry");
    e.set_placeholder_text(Some(placeholder));
    e.set_hexpand(true);
    e
}

fn make_password_entry(placeholder: &str) -> gtk::PasswordEntry {
    let e = gtk::PasswordEntry::builder().show_peek_icon(true).build();
    e.add_css_class("music-settings-entry");
    e.set_placeholder_text(Some(placeholder));
    e.set_hexpand(true);
    e
}

fn make_busy_row(initial_text: &str) -> (gtk::Box, gtk::Label, gtk::Button) {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    row.add_css_class("music-settings-busy");
    let spin = gtk::Spinner::builder().spinning(true).build();
    spin.set_size_request(18, 18);
    let lbl = make_wrapped_label(initial_text, &["music-settings-busy-label"], 0.0, 3);
    lbl.set_hexpand(true);
    let cancel_btn = make_action_button("キャンセル", "secondary");
    row.append(&spin);
    row.append(&lbl);
    row.append(&cancel_btn);
    row.set_visible(false);
    (row, lbl, cancel_btn)
}

fn confirm_action(
    ctx: &AppContext,
    heading: &str,
    body: &str,
    confirm_label: &str,
    on_confirm: impl Fn() + 'static,
) {
    let dlg = adw::AlertDialog::builder()
        .heading(heading)
        .body(body)
        .build();
    dlg.add_response("cancel", "キャンセル");
    dlg.add_response("ok", confirm_label);
    dlg.set_response_appearance("ok", adw::ResponseAppearance::Destructive);
    dlg.set_default_response(Some("cancel"));
    dlg.set_close_response("cancel");
    dlg.connect_response(None, move |_, resp| {
        if resp == "ok" {
            on_confirm();
        }
    });
    dlg.present(ctx.window().as_ref());
}

fn scroll_to_widget(scroller: &gtk::ScrolledWindow, target: &gtk::Widget) {
    let Some(content) = scroller.child() else {
        return;
    };
    if let Some(bounds) = target.compute_bounds(&content) {
        let vadj = scroller.vadjustment();
        let target_y = (bounds.y() as f64 - 16.0).max(0.0);
        let max_y = (vadj.upper() - vadj.page_size()).max(0.0);
        vadj.set_value(target_y.min(max_y));
    }
}

fn build_checklist_row(title: &str) -> (gtk::Box, gtk::Box, gtk::Label) {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.add_css_class("music-settings-check-row");
    let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    dot.add_css_class("music-settings-dot");
    dot.set_valign(gtk::Align::Center);
    dot.set_size_request(8, 8);
    let key_lbl = make_label(title, &["music-settings-check-key"], 0.0, false);
    let val_lbl = make_wrapped_label("—", &["music-settings-check-val"], 0.0, 2);
    val_lbl.set_hexpand(true);
    row.append(&dot);
    row.append(&key_lbl);
    row.append(&val_lbl);
    (row, dot, val_lbl)
}

fn selected_cookies_spec(
    dd: &gtk::DropDown,
    custom_entry: &gtk::Entry,
    options: &[BrowserOption],
) -> String {
    let idx = dd.selected() as usize;
    if let Some(opt) = options.get(idx) {
        opt.spec.clone()
    } else {
        custom_entry.text().trim().to_string()
    }
}

fn format_spotify_account_result(data: &Map<String, Value>) -> String {
    let display = data
        .get("display_name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let username = data
        .get("username")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let product = data
        .get("product")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let who = if !display.is_empty() && !username.is_empty() && display != username {
        format!("{display} (@{username})")
    } else if !display.is_empty() {
        display.to_string()
    } else if !username.is_empty() {
        username.to_string()
    } else {
        "Spotify アカウント".to_string()
    };
    let product_lower = product.to_ascii_lowercase();
    let plan = match product_lower.as_str() {
        "premium" => "Premium",
        "free" | "open" => "Free",
        "" => "",
        _ => product,
    };
    if plan.is_empty() {
        who
    } else {
        format!("{who} · プラン: {plan}")
    }
}

fn run_in_thread<T: Send + 'static>(
    name: &str,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(T) + 'static,
) {
    let (tx, rx) = std::sync::mpsc::channel::<T>();
    if let Err(err) = thread::Builder::new().name(name.to_string()).spawn(move || {
        let res = work();
        let _ = tx.send(res);
    }) {
        crate::common::log(&format!("settings: failed to spawn worker {name}: {err}"));
        return;
    }
    let mut done_opt = Some(done);
    glib::timeout_add_local(std::time::Duration::from_millis(30), move || {
        match rx.try_recv() {
            Ok(res) => {
                if let Some(cb) = done_opt.take() {
                    cb(res);
                }
                glib::ControlFlow::Break
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
        }
    });
}

fn release_soloist_then(ctx: &AppContext, cont: impl FnOnce() + 'static) {
    if ctx.store().connected() && ctx.store().supports("soloist_release") {
        let cont_cell = RefCell::new(Some(cont));
        ctx.client().request(
            "soloist_release",
            Map::new(),
            None,
            None,
            Some(Box::new(move |_| {
                if let Some(f) = cont_cell.borrow_mut().take() {
                    f();
                }
            })),
        );
    } else {
        cont();
    }
}

pub fn build(ctx: &AppContext, focus_service: &str) -> adw::NavigationPage {
    let sc = PageScaffold::new("サービス連携・設定", "settings");

    let root = gtk::Box::new(gtk::Orientation::Vertical, 20);
    root.add_css_class("music-settings-root");

    let clamp = adw::Clamp::builder()
        .maximum_size(760)
        .tightening_threshold(560)
        .child(&root)
        .build();
    sc.content.append(&clamp);

    // ページ見出し
    let hdr_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let hdr_texts = gtk::Box::new(gtk::Orientation::Vertical, 4);
    hdr_texts.set_hexpand(true);
    hdr_texts.append(&page_title("サービス連携・設定"));
    hdr_texts.append(&make_wrapped_label(
        "Spotify と YouTube Music の接続・音声再生・プレイリスト同期をこの画面でまとめて管理できます。",
        &["music-settings-lead"],
        0.0,
        3,
    ));
    hdr_row.append(&hdr_texts);

    let refresh_btn = capsule_button("状態を更新", Some("music-sync-symbolic"), false);
    refresh_btn.set_valign(gtk::Align::Start);
    refresh_btn.set_margin_top(6);
    hdr_row.append(&refresh_btn);
    root.append(&hdr_row);

    // 上部サマリーカード (2 枚横並び)
    let sum_row = gtk::Box::new(gtk::Orientation::Horizontal, 14);
    sum_row.set_homogeneous(true);

    let make_summary_card = |title: &str| -> (gtk::Button, gtk::Label, gtk::Label, gtk::Label) {
        let btn = gtk::Button::new();
        btn.add_css_class("music-settings-summary");
        btn.set_has_frame(false);
        let box_ = gtk::Box::new(gtk::Orientation::Vertical, 6);
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let t = make_label(title, &["music-settings-summary-title"], 0.0, true);
        t.set_hexpand(true);
        let badge = make_badge();
        top.append(&t);
        top.append(&badge);
        let line1 = make_wrapped_label("—", &["music-settings-summary-line"], 0.0, 2);
        let line2 = make_wrapped_label("—", &["music-settings-summary-line"], 0.0, 2);
        box_.append(&top);
        box_.append(&line1);
        box_.append(&line2);
        btn.set_child(Some(&box_));
        (btn, badge, line1, line2)
    };

    let (sp_sum_btn, sp_sum_badge, sp_sum_line1, sp_sum_line2) = make_summary_card("Spotify");
    let (yt_sum_btn, yt_sum_badge, yt_sum_line1, yt_sum_line2) =
        make_summary_card("YouTube Music");
    sum_row.append(&sp_sum_btn);
    sum_row.append(&yt_sum_btn);
    root.append(&sum_row);

    // =========================================================================
    // カード 1: Spotify 連携
    // =========================================================================
    let sp_card = make_card();
    root.append(&sp_card);

    let sp_card_hdr = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    let sp_title = make_label("Spotify", &["music-settings-card-title"], 0.0, false);
    sp_title.set_hexpand(true);
    let sp_badge = make_badge();
    sp_card_hdr.append(&sp_title);
    sp_card_hdr.append(&sp_badge);
    sp_card.append(&sp_card_hdr);
    sp_card.append(&make_feature_chips(&[
        "曲・プレイリスト検索",
        "マイプレイリスト表示",
        "ライブラリ保存",
        "アプリ内再生 (Premium)",
    ]));

    // --- Spotify ステップ 1: アカウント連携 ---
    let sp_acc_block = make_subblock();
    sp_acc_block.append(&make_label(
        "ステップ 1 · アカウント連携（検索・マイプレイリスト・曲の保存）",
        &["music-settings-block-title"],
        0.0,
        true,
    ));
    sp_acc_block.append(&make_wrapped_label(
        "ブラウザで Spotify にログインするだけで、検索・マイプレイリストの表示・プレイリストへの曲保存が使えるようになります。",
        &["music-settings-desc"],
        0.0,
        3,
    ));

    let (sp_acc_status_row, sp_acc_dot, sp_acc_status_lbl) = make_status_row();
    sp_acc_block.append(&sp_acc_status_row);

    let sp_acc_btns = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let sp_login_btn = make_action_button("ブラウザで Spotify にログイン", "primary");
    let sp_test_btn = make_action_button("接続テスト", "secondary");
    let sp_relogin_btn = make_action_button("再ログイン", "secondary");
    let sp_disconnect_btn = make_action_button("連携を解除", "danger");
    sp_acc_btns.append(&sp_login_btn);
    sp_acc_btns.append(&sp_test_btn);
    sp_acc_btns.append(&sp_relogin_btn);
    sp_acc_btns.append(&sp_disconnect_btn);
    sp_acc_block.append(&sp_acc_btns);

    let (sp_acc_busy, sp_acc_busy_lbl, sp_acc_cancel_btn) =
        make_busy_row("ブラウザで Spotify のログインを完了してください…");
    sp_acc_block.append(&sp_acc_busy);

    let sp_acc_feedback = make_feedback_label();
    sp_acc_block.append(&sp_acc_feedback);

    // 詳細設定 (カスタム Client ID)
    let sp_adv_expander = gtk::Expander::new(Some("詳細設定（独自の Client ID を使う場合）"));
    sp_adv_expander.add_css_class("music-settings-expander");
    let sp_adv_box = gtk::Box::new(gtk::Orientation::Vertical, 10);
    sp_adv_box.set_margin_top(8);
    sp_adv_box.append(&make_wrapped_label(
        "通常は設定不要（標準 ID を使用）です。自分の Spotify Developer アプリを使う場合のみ Client ID を入力し、Redirect URI に下のアドレスを登録してください。",
        &["music-settings-desc"],
        0.0,
        4,
    ));

    let sp_redir_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let sp_redir_lbl = make_label(
        "Redirect URI: http://127.0.0.1:19872/login",
        &["music-settings-mono"],
        0.0,
        true,
    );
    sp_redir_lbl.set_hexpand(true);
    sp_redir_lbl.set_selectable(true);
    let sp_copy_redir_btn = make_action_button("URI をコピー", "secondary");
    let sp_dev_link = gtk::LinkButton::with_label(SPOTIFY_DASHBOARD_URL, "Dashboard を開く");
    sp_dev_link.add_css_class("music-settings-link");
    sp_redir_row.append(&sp_redir_lbl);
    sp_redir_row.append(&sp_copy_redir_btn);
    sp_redir_row.append(&sp_dev_link);
    sp_adv_box.append(&sp_redir_row);

    let sp_cid_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let sp_cid_entry = make_entry("Client ID（空のままなら標準値を使用）");
    let sp_cid_save_btn = make_action_button("保存", "secondary");
    let sp_cid_reset_btn = make_action_button("既定に戻す", "secondary");
    sp_cid_row.append(&sp_cid_entry);
    sp_cid_row.append(&sp_cid_save_btn);
    sp_cid_row.append(&sp_cid_reset_btn);
    sp_adv_box.append(&sp_cid_row);

    sp_adv_expander.set_child(Some(&sp_adv_box));
    sp_acc_block.append(&sp_adv_expander);
    sp_card.append(&sp_acc_block);

    // --- Spotify ステップ 2: Soloist 音声再生 ---
    let sp_sol_block = make_subblock();
    sp_sol_block.append(&make_label(
        "ステップ 2 · アプリ内音声再生（Spotify Soloist · Premium 必須）",
        &["music-settings-block-title"],
        0.0,
        true,
    ));
    sp_sol_block.append(&make_wrapped_label(
        "このアプリから Spotify の曲を直接再生するための設定です（Spotify Premium アカウントが必要です）。",
        &["music-settings-desc"],
        0.0,
        3,
    ));

    let sp_sol_checks = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let (sol_r1, sol_bin_dot, sol_bin_val) = build_checklist_row("再生エンジン");
    let (sol_r2, sol_key_dot, sol_key_val) = build_checklist_row("API キー");
    let (sol_r3, sol_pair_dot, sol_pair_val) = build_checklist_row("Connect 接続");
    sp_sol_checks.append(&sol_r1);
    sp_sol_checks.append(&sol_r2);
    sp_sol_checks.append(&sol_r3);
    sp_sol_block.append(&sp_sol_checks);

    let sp_sol_steps = make_wrapped_label(
        "1. 下のリンクから Soloist API キーを発行してコピーします\n2. 下の欄に API キーを貼り付けて「セットアップしてペアリング」を押します\n3. 同じ Wi-Fi / LAN にあるスマホや PC の公式 Spotify アプリで「デバイスに接続」→「ミュージック」を選びます（Web ブラウザ版はローカル検索非対応）",
        &["music-settings-steps"],
        0.0,
        5,
    );
    sp_sol_block.append(&sp_sol_steps);

    let sol_link_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let sol_link = gtk::LinkButton::with_label(
        SPOTIFY_SOLOIST_URL,
        "Spotify for Developers で Soloist API キーを発行",
    );
    sol_link.add_css_class("music-settings-link");
    sol_link.set_hexpand(true);
    sol_link.set_halign(gtk::Align::Start);
    let sol_update_btn = make_action_button("再生エンジンを更新", "secondary");
    sol_link_row.append(&sol_link);
    sol_link_row.append(&sol_update_btn);
    sp_sol_block.append(&sol_link_row);

    let sol_input_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let sol_key_entry = make_password_entry("Soloist API キーを入力");
    let sol_setup_btn = make_action_button("セットアップしてペアリング", "primary");
    let sol_unpair_btn = make_action_button("ペアリング解除", "danger");
    sol_input_row.append(&sol_key_entry);
    sol_input_row.append(&sol_setup_btn);
    sol_input_row.append(&sol_unpair_btn);
    sp_sol_block.append(&sol_input_row);

    let (sol_busy, sol_busy_lbl, sol_cancel_btn) =
        make_busy_row("Spotify Soloist のセットアップを実行しています…");
    sp_sol_block.append(&sol_busy);

    let sol_feedback = make_feedback_label();
    sp_sol_block.append(&sol_feedback);
    sp_card.append(&sp_sol_block);

    // --- Spotify ステップ 3: 公開プレイリスト取り込み・自動同期 ---
    let sp_sync_block = make_subblock();
    sp_sync_block.append(&make_label(
        "ステップ 3 · 公開プレイリスト取り込みと自動同期",
        &["music-settings-block-title"],
        0.0,
        true,
    ));
    let sp_sync_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let sp_sync_lbl = make_wrapped_label("—", &["music-settings-desc"], 0.0, 2);
    sp_sync_lbl.set_hexpand(true);
    let sp_import_btn = make_action_button("URL から取り込む…", "secondary");
    let sp_sync_now_btn = make_action_button("今すぐすべて同期", "secondary");
    sp_sync_row.append(&sp_sync_lbl);
    sp_sync_row.append(&sp_import_btn);
    sp_sync_row.append(&sp_sync_now_btn);
    sp_sync_block.append(&sp_sync_row);
    sp_card.append(&sp_sync_block);

    // =========================================================================
    // カード 2: YouTube Music 連携
    // =========================================================================
    let yt_card = make_card();
    root.append(&yt_card);

    let yt_card_hdr = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    let yt_title = make_label("YouTube Music", &["music-settings-card-title"], 0.0, false);
    yt_title.set_hexpand(true);
    let yt_badge = make_badge();
    yt_card_hdr.append(&yt_title);
    yt_card_hdr.append(&yt_badge);
    yt_card.append(&yt_card_hdr);
    yt_card.append(&make_feature_chips(&[
        "検索・再生（ログイン不要）",
        "ブラウザ Cookie 再生",
        "マイプレイリスト表示",
        "曲追加・ライブラリ保存",
    ]));

    // --- YouTube Music パート 1: 再生とブラウザ Cookie ---
    let yt_cookie_block = make_subblock();
    yt_cookie_block.append(&make_label(
        "パート 1 · 再生とブラウザ Cookie 設定",
        &["music-settings-block-title"],
        0.0,
        true,
    ));
    yt_cookie_block.append(&make_wrapped_label(
        "YouTube / YouTube Music の検索と再生はログイン不要ですぐに使えます。年齢制限のある曲やログインが必要な曲も再生したい場合は、普段ログインしているブラウザを選んでください。",
        &["music-settings-desc"],
        0.0,
        4,
    ));

    let browser_options = Rc::new(discover_browser_options(Path::new(&home_dir())));
    let mut dd_labels: Vec<String> = browser_options.iter().map(|o| o.label.clone()).collect();
    dd_labels.push("カスタム指定…".to_string());
    let dd_refs: Vec<&str> = dd_labels.iter().map(String::as_str).collect();
    let yt_browser_dd = gtk::DropDown::from_strings(&dd_refs);
    yt_browser_dd.add_css_class("music-settings-dropdown");
    yt_browser_dd.set_hexpand(true);

    let yt_browser_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    yt_browser_row.append(&yt_browser_dd);
    let yt_cookie_save_btn = make_action_button("設定を保存", "primary");
    let yt_cookie_test_btn = make_action_button("再生テスト", "secondary");
    yt_browser_row.append(&yt_cookie_save_btn);
    yt_browser_row.append(&yt_cookie_test_btn);
    yt_cookie_block.append(&yt_browser_row);

    let yt_custom_entry = make_entry("例: chromium または chrome:/path/to/profile");
    yt_custom_entry.set_visible(false);
    yt_cookie_block.append(&yt_custom_entry);

    let yt_browser_detail = make_wrapped_label("", &["music-settings-hint"], 0.0, 2);
    yt_cookie_block.append(&yt_browser_detail);

    let (yt_cookie_busy, _, _) = make_busy_row("YouTube Music の再生テストを実行しています…");
    // テスト専用の簡易ビジー行（キャンセル不要）
    if let Some(last) = yt_cookie_busy.last_child() {
        last.set_visible(false);
    }
    yt_cookie_block.append(&yt_cookie_busy);

    let yt_cookie_feedback = make_feedback_label();
    yt_cookie_block.append(&yt_cookie_feedback);
    yt_card.append(&yt_cookie_block);

    // --- YouTube Music パート 2: Google アカウント連携 ---
    let yt_acc_block = make_subblock();
    yt_acc_block.append(&make_label(
        "パート 2 · Google アカウント連携（マイプレイリスト・曲追加・保存）",
        &["music-settings-block-title"],
        0.0,
        true,
    ));
    yt_acc_block.append(&make_wrapped_label(
        "Google アカウントを連携すると、自分の YouTube Music プレイリストをサイドバーに表示したり、プレイリストへの曲追加・ライブラリ保存ができるようになります。",
        &["music-settings-desc"],
        0.0,
        4,
    ));

    let (yt_acc_status_row, yt_acc_dot, yt_acc_status_lbl) = make_status_row();
    yt_acc_block.append(&yt_acc_status_row);

    let yt_acc_btns = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let yt_json_btn = make_action_button("OAuth JSON ファイルを選んでログイン…", "primary");
    let yt_saved_login_btn = make_action_button("保存済みの設定でログイン", "secondary");
    let yt_test_btn = make_action_button("接続テスト", "secondary");
    let yt_disconnect_btn = make_action_button("連携を解除", "danger");
    yt_acc_btns.append(&yt_json_btn);
    yt_acc_btns.append(&yt_saved_login_btn);
    yt_acc_btns.append(&yt_test_btn);
    yt_acc_btns.append(&yt_disconnect_btn);
    yt_acc_block.append(&yt_acc_btns);

    let (yt_acc_busy, yt_acc_busy_lbl, yt_acc_cancel_btn) =
        make_busy_row("ブラウザで Google アカウントの許可を完了してください…");
    yt_acc_block.append(&yt_acc_busy);

    let yt_acc_feedback = make_feedback_label();
    yt_acc_block.append(&yt_acc_feedback);

    // クライアント ID / シークレット直接入力
    let yt_manual_expander =
        gtk::Expander::new(Some("クライアント ID / シークレットを直接入力してログイン"));
    yt_manual_expander.add_css_class("music-settings-expander");
    let yt_manual_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
    yt_manual_box.set_margin_top(8);
    let yt_cid_entry = make_entry("クライアント ID（例: 123456.apps.googleusercontent.com）");
    let yt_csec_entry = make_password_entry("クライアント シークレット");
    let yt_manual_login_btn = make_action_button("入力内容でログイン", "secondary");
    yt_manual_login_btn.set_halign(gtk::Align::Start);
    yt_manual_box.append(&yt_cid_entry);
    yt_manual_box.append(&yt_csec_entry);
    yt_manual_box.append(&yt_manual_login_btn);
    yt_manual_expander.set_child(Some(&yt_manual_box));
    yt_acc_block.append(&yt_manual_expander);

    // はじめての設定手順
    let yt_guide_expander = gtk::Expander::new(Some("はじめての設定手順（3 ステップ）"));
    yt_guide_expander.add_css_class("music-settings-expander");
    yt_guide_expander.set_expanded(!youtube_account::is_connected());
    let yt_guide_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
    yt_guide_box.set_margin_top(8);
    yt_guide_box.append(&make_wrapped_label(
        "1. 下の「YouTube Data API v3 を有効化」を開き、プロジェクトで API を有効にします\n2. 「OAuth クライアントを作成」から種類に「デスクトップ アプリ」を選んで作成し、JSON ファイルをダウンロードします\n3. 上の「OAuth JSON ファイルを選んでログイン…」でそのファイルを選ぶと、ブラウザでログインできます",
        &["music-settings-steps"],
        0.0,
        6,
    ));
    let yt_links_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    let yt_api_link =
        gtk::LinkButton::with_label(YOUTUBE_API_CONSOLE_URL, "1. YouTube Data API v3 を有効化");
    yt_api_link.add_css_class("music-settings-link");
    let yt_cred_link =
        gtk::LinkButton::with_label(GOOGLE_OAUTH_CREDS_URL, "2. OAuth クライアントを作成");
    yt_cred_link.add_css_class("music-settings-link");
    yt_links_row.append(&yt_api_link);
    yt_links_row.append(&yt_cred_link);
    yt_guide_box.append(&yt_links_row);
    yt_guide_expander.set_child(Some(&yt_guide_box));
    yt_acc_block.append(&yt_guide_expander);

    yt_card.append(&yt_acc_block);

    // =========================================================================
    // 状態管理 & 描画更新
    // =========================================================================
    struct PageState {
        ctx: AppContext,
        syncing: Cell<bool>,
        daemon: DaemonIntegrationSnapshot,
        sp_oauth_busy: bool,
        sp_test_busy: bool,
        sol_busy: bool,
        sol_handle: Option<SetupHandle>,
        yt_cookie_busy: bool,
        yt_oauth_busy: bool,
        yt_cancel: Option<Arc<AtomicBool>>,
        fetch_token: u64,
    }

    let state = Rc::new(RefCell::new(PageState {
        ctx: ctx.clone(),
        syncing: Cell::new(false),
        daemon: DaemonIntegrationSnapshot {
            spotify_redirect_uri: "http://127.0.0.1:19872/login".to_string(),
            spotify_using_default_client_id: true,
            ..Default::default()
        },
        sp_oauth_busy: false,
        sp_test_busy: false,
        sol_busy: false,
        sol_handle: None,
        yt_cookie_busy: false,
        yt_oauth_busy: false,
        yt_cancel: None,
        fetch_token: 0,
    }));

    let apply_ui = {
        let state = Rc::clone(&state);
        let browser_options = Rc::clone(&browser_options);

        let sp_sum_badge = sp_sum_badge.clone();
        let sp_sum_line1 = sp_sum_line1.clone();
        let sp_sum_line2 = sp_sum_line2.clone();
        let yt_sum_badge = yt_sum_badge.clone();
        let yt_sum_line1 = yt_sum_line1.clone();
        let yt_sum_line2 = yt_sum_line2.clone();

        let sp_badge = sp_badge.clone();
        let sp_acc_dot = sp_acc_dot.clone();
        let sp_acc_status_lbl = sp_acc_status_lbl.clone();
        let sp_login_btn = sp_login_btn.clone();
        let sp_test_btn = sp_test_btn.clone();
        let sp_relogin_btn = sp_relogin_btn.clone();
        let sp_disconnect_btn = sp_disconnect_btn.clone();
        let sp_acc_busy = sp_acc_busy.clone();
        let sp_cid_entry = sp_cid_entry.clone();
        let sp_cid_save_btn = sp_cid_save_btn.clone();
        let sp_cid_reset_btn = sp_cid_reset_btn.clone();
        let sp_redir_lbl = sp_redir_lbl.clone();

        let sol_bin_dot = sol_bin_dot.clone();
        let sol_bin_val = sol_bin_val.clone();
        let sol_key_dot = sol_key_dot.clone();
        let sol_key_val = sol_key_val.clone();
        let sol_pair_dot = sol_pair_dot.clone();
        let sol_pair_val = sol_pair_val.clone();
        let sol_key_entry = sol_key_entry.clone();
        let sol_setup_btn = sol_setup_btn.clone();
        let sol_update_btn = sol_update_btn.clone();
        let sol_unpair_btn = sol_unpair_btn.clone();
        let sol_busy = sol_busy.clone();

        let sp_sync_lbl = sp_sync_lbl.clone();
        let sp_import_btn = sp_import_btn.clone();
        let sp_sync_now_btn = sp_sync_now_btn.clone();

        let yt_badge = yt_badge.clone();
        let yt_browser_dd = yt_browser_dd.clone();
        let yt_custom_entry = yt_custom_entry.clone();
        let yt_browser_detail = yt_browser_detail.clone();
        let yt_cookie_save_btn = yt_cookie_save_btn.clone();
        let yt_cookie_test_btn = yt_cookie_test_btn.clone();
        let yt_cookie_busy = yt_cookie_busy.clone();

        let yt_acc_dot = yt_acc_dot.clone();
        let yt_acc_status_lbl = yt_acc_status_lbl.clone();
        let yt_json_btn = yt_json_btn.clone();
        let yt_saved_login_btn = yt_saved_login_btn.clone();
        let yt_test_btn = yt_test_btn.clone();
        let yt_disconnect_btn = yt_disconnect_btn.clone();
        let yt_acc_busy = yt_acc_busy.clone();
        let yt_manual_login_btn = yt_manual_login_btn.clone();

        Rc::new(move |sync_inputs: bool| {
            let st = state.borrow();
            let d = &st.daemon;
            let sol = soloist_setup::status();
            let yt_acc = youtube_account::status();
            let online = st.ctx.store().connected();
            let imp_total = st.ctx.import_count();
            let imp_auto = st.ctx.auto_sync_count();

            st.syncing.set(true);

            // --- Spotify サマリー & カード ---
            let sp_ready_all = d.spotify_connected && (!d.soloist_enabled || sol.paired);
            let sp_partial = d.spotify_connected || sol.paired || sol.has_api_key;
            if sp_ready_all {
                set_badge(&sp_badge, "連携済み", "ok");
                set_badge(&sp_sum_badge, "連携済み", "ok");
            } else if sp_partial {
                set_badge(&sp_badge, "一部未設定", "warn");
                set_badge(&sp_sum_badge, "一部未設定", "warn");
            } else {
                set_badge(&sp_badge, "未連携", "off");
                set_badge(&sp_sum_badge, "未連携", "off");
            }

            let acc_sum = if !online {
                "cliamp 未接続".to_string()
            } else if d.spotify_connected {
                if d.spotify_username.is_empty() {
                    "アカウント: 連携済み".to_string()
                } else {
                    format!("アカウント: {}", d.spotify_username)
                }
            } else {
                "アカウント: 未連携".to_string()
            };
            let sol_sum = if sol.paired {
                "音声再生 (Soloist): 接続済み".to_string()
            } else if sol.has_api_key {
                "音声再生 (Soloist): ペアリング待ち".to_string()
            } else {
                "音声再生 (Soloist): 未設定".to_string()
            };
            sp_sum_line1.set_text(&acc_sum);
            sp_sum_line2.set_text(&sol_sum);

            // Spotify ステップ 1
            if !online {
                set_dot(&sp_acc_dot, "off");
                sp_acc_status_lbl
                    .set_text("cliamp に接続されていないため、Spotify の状態を確認できません。");
            } else if st.sp_oauth_busy || d.spotify_oauth_in_progress {
                set_dot(&sp_acc_dot, "busy");
                sp_acc_status_lbl.set_text("ブラウザで Spotify の承認を待っています…");
            } else if d.spotify_connected {
                set_dot(&sp_acc_dot, "ok");
                let who = if d.spotify_username.is_empty() {
                    "連携済み".to_string()
                } else {
                    format!("連携済み · アカウント: {}", d.spotify_username)
                };
                let cid_note = if d.spotify_using_default_client_id {
                    "標準 Client ID"
                } else {
                    "独自 Client ID"
                };
                sp_acc_status_lbl.set_text(&format!("{who}（{cid_note}）"));
            } else {
                set_dot(&sp_acc_dot, "off");
                sp_acc_status_lbl.set_text("未連携 · ブラウザでログインすると曲検索やマイプレイリストが使えます。");
            }

            let sp_busy_now = st.sp_oauth_busy || d.spotify_oauth_in_progress;
            sp_acc_busy.set_visible(sp_busy_now);
            sp_login_btn.set_visible(!d.spotify_connected);
            sp_login_btn.set_sensitive(online && !sp_busy_now && !st.sp_test_busy);
            sp_test_btn.set_visible(d.spotify_connected);
            sp_test_btn.set_sensitive(online && !sp_busy_now && !st.sp_test_busy);
            sp_relogin_btn.set_visible(d.spotify_connected);
            sp_relogin_btn.set_sensitive(online && !sp_busy_now && !st.sp_test_busy);
            sp_disconnect_btn.set_visible(d.spotify_connected);
            sp_disconnect_btn.set_sensitive(online && !sp_busy_now && !st.sp_test_busy);

            sp_redir_lbl.set_text(&format!("Redirect URI: {}", d.spotify_redirect_uri));
            if sync_inputs {
                sp_cid_entry.set_text(&d.spotify_custom_client_id);
            }
            sp_cid_save_btn.set_sensitive(online && !sp_busy_now);
            sp_cid_reset_btn
                .set_sensitive(online && !sp_busy_now && !d.spotify_using_default_client_id);

            // Spotify ステップ 2 (Soloist)
            set_dot(&sol_bin_dot, if sol.binary_installed { "ok" } else { "warn" });
            let bin_text = if sol.binary_installed {
                if sol.version.is_empty() {
                    "導入済み".to_string()
                } else {
                    format!("導入済み ({})", sol.version)
                }
            } else {
                "未導入（セットアップ開始時に自動で導入します）".to_string()
            };
            sol_bin_val.set_text(&bin_text);

            set_dot(&sol_key_dot, if sol.has_api_key { "ok" } else { "off" });
            sol_key_val.set_text(if sol.has_api_key {
                "登録済み"
            } else {
                "未登録（下のリンクから取得して貼り付けてください）"
            });

            set_dot(
                &sol_pair_dot,
                if st.sol_busy {
                    "busy"
                } else if sol.paired && (!online || d.soloist_ready || sol.binary_installed) {
                    "ok"
                } else {
                    "off"
                },
            );
            sol_pair_val.set_text(if st.sol_busy {
                "ペアリングを実行しています…"
            } else if sol.paired {
                "ペアリング済み（デバイス名「ミュージック」）"
            } else {
                "未ペアリング"
            });

            sol_key_entry.set_placeholder_text(Some(if sol.has_api_key {
                "登録済み（変更する場合のみ入力）"
            } else {
                "Soloist API キーを入力"
            }));
            sol_key_entry.set_sensitive(!st.sol_busy);
            sol_setup_btn.set_label(if sol.has_api_key && sol.paired {
                "再ペアリング"
            } else {
                "セットアップしてペアリング"
            });
            sol_setup_btn.set_sensitive(!st.sol_busy);
            sol_update_btn.set_visible(sol.binary_installed);
            sol_update_btn.set_sensitive(!st.sol_busy);
            sol_unpair_btn.set_visible(sol.paired || sol.has_api_key);
            sol_unpair_btn.set_sensitive(!st.sol_busy);
            sol_busy.set_visible(st.sol_busy);

            // Spotify ステップ 3 (取り込み)
            sp_sync_lbl.set_text(&format!(
                "取り込み済み: {imp_total} 件（自動同期 ON: {imp_auto} 件）"
            ));
            let can_import = online && st.ctx.store().supports("playlist_add");
            sp_import_btn.set_sensitive(can_import);
            sp_sync_now_btn.set_sensitive(online);

            // --- YouTube Music サマリー & カード ---
            if yt_acc.connected {
                set_badge(&yt_badge, "Google 連携済み", "ok");
                set_badge(&yt_sum_badge, "Google 連携済み", "ok");
            } else if !d.ytmusic_cookies_from.is_empty() {
                set_badge(&yt_badge, "Cookie 設定済み", "warn");
                set_badge(&yt_sum_badge, "Cookie 設定済み", "warn");
            } else {
                set_badge(&yt_badge, "標準モード", "off");
                set_badge(&yt_sum_badge, "標準モード", "off");
            }

            let cookie_lbl = friendly_cookies_label(&d.ytmusic_cookies_from, &browser_options);
            yt_sum_line1.set_text(&format!("再生 Cookie: {cookie_lbl}"));
            yt_sum_line2.set_text(&if yt_acc.connected {
                if yt_acc.channel_title.is_empty() {
                    "Google アカウント: 連携済み".to_string()
                } else {
                    format!("Google アカウント: {}", yt_acc.channel_title)
                }
            } else {
                "Google アカウント: 未連携".to_string()
            });

            if sync_inputs {
                let current_cf = d.ytmusic_cookies_from.trim();
                if let Some(pos) = browser_options.iter().position(|o| o.spec == current_cf) {
                    yt_browser_dd.set_selected(pos as u32);
                    yt_custom_entry.set_visible(false);
                    yt_browser_detail.set_text(&browser_options[pos].detail);
                } else {
                    yt_browser_dd.set_selected(browser_options.len() as u32);
                    yt_custom_entry.set_text(current_cf);
                    yt_custom_entry.set_visible(true);
                    yt_browser_detail.set_text(
                        "任意の yt-dlp --cookies-from-browser 形式を指定しています",
                    );
                }
            }

            yt_browser_dd.set_sensitive(online && !st.yt_cookie_busy);
            yt_custom_entry.set_sensitive(online && !st.yt_cookie_busy);
            yt_cookie_save_btn.set_sensitive(online && !st.yt_cookie_busy);
            yt_cookie_test_btn.set_sensitive(online && !st.yt_cookie_busy);
            yt_cookie_busy.set_visible(st.yt_cookie_busy);

            // YouTube Music パート 2 (Google アカウント)
            if st.yt_oauth_busy {
                set_dot(&yt_acc_dot, "busy");
                yt_acc_status_lbl.set_text("ブラウザで Google アカウントの認証を待っています…");
            } else if yt_acc.connected {
                set_dot(&yt_acc_dot, "ok");
                let ch = match (
                    yt_acc.channel_title.is_empty(),
                    yt_acc.channel_handle.is_empty(),
                ) {
                    (false, false) => {
                        format!("{} ({})", yt_acc.channel_title, yt_acc.channel_handle)
                    }
                    (false, true) => yt_acc.channel_title.clone(),
                    _ => "チャンネル連携済み".to_string(),
                };
                yt_acc_status_lbl.set_text(&format!("連携済み · {ch}"));
            } else if yt_acc.has_client_config {
                set_dot(&yt_acc_dot, "warn");
                yt_acc_status_lbl.set_text(&format!(
                    "OAuth クライアント設定済み（{}）· 「保存済みの設定でログイン」から再接続できます。",
                    yt_acc.client_id_preview
                ));
            } else {
                set_dot(&yt_acc_dot, "off");
                yt_acc_status_lbl.set_text(
                    "未連携 · ログインすると自分の YouTube Music プレイリストや保存機能が使えます。",
                );
            }

            yt_acc_busy.set_visible(st.yt_oauth_busy);
            yt_json_btn.set_label(if yt_acc.connected {
                "別の OAuth JSON で切り替え…"
            } else {
                "OAuth JSON ファイルを選んでログイン…"
            });
            yt_json_btn.set_sensitive(!st.yt_oauth_busy);
            yt_saved_login_btn.set_visible(yt_acc.has_client_config);
            yt_saved_login_btn.set_label(if yt_acc.connected {
                "再ログイン"
            } else {
                "保存済みの設定でログイン"
            });
            yt_saved_login_btn.set_sensitive(!st.yt_oauth_busy);
            yt_test_btn.set_visible(yt_acc.connected);
            yt_test_btn.set_sensitive(!st.yt_oauth_busy);
            yt_disconnect_btn.set_visible(yt_acc.connected || yt_acc.has_client_config);
            yt_disconnect_btn.set_sensitive(!st.yt_oauth_busy);
            yt_manual_login_btn.set_sensitive(!st.yt_oauth_busy);

            st.syncing.set(false);
        })
    };

    let parse_daemon_snapshot = |resp: &Response| -> DaemonIntegrationSnapshot {
        let sp = resp.data.get("spotify").and_then(Value::as_object);
        let sol = resp.data.get("soloist").and_then(Value::as_object);
        let yt = resp.data.get("ytmusic").and_then(Value::as_object);
        let s_str = |m: Option<&Map<String, Value>>, k: &str| -> String {
            m.and_then(|o| o.get(k))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        let s_bool = |m: Option<&Map<String, Value>>, k: &str| -> bool {
            m.and_then(|o| o.get(k))
                .and_then(Value::as_bool)
                .unwrap_or(false)
        };
        let redir = s_str(sp, "redirect_uri");
        DaemonIntegrationSnapshot {
            daemon_online: true,
            spotify_connected: s_bool(sp, "connected"),
            spotify_username: s_str(sp, "username"),
            spotify_custom_client_id: s_str(sp, "custom_client_id"),
            spotify_using_default_client_id: sp
                .and_then(|o| o.get("using_default_client_id"))
                .and_then(Value::as_bool)
                .unwrap_or(true),
            spotify_redirect_uri: if redir.is_empty() {
                "http://127.0.0.1:19872/login".to_string()
            } else {
                redir
            },
            spotify_oauth_in_progress: s_bool(sp, "oauth_in_progress"),
            soloist_enabled: s_bool(sol, "enabled"),
            soloist_ready: s_bool(sol, "ready"),
            ytmusic_cookies_from: s_str(yt, "cookies_from"),
        }
    };

    let refresh_all = {
        let ctx = ctx.clone();
        let state = Rc::clone(&state);
        let apply_ui = Rc::clone(&apply_ui);
        let page_w = sc.page.downgrade();
        Rc::new(move |sync_inputs: bool| {
            if page_w.upgrade().is_none() {
                return;
            }
            apply_ui(false);
            if !ctx.store().connected() || !ctx.store().supports("integrations_status") {
                return;
            }
            let tok = {
                let mut st = state.borrow_mut();
                st.fetch_token += 1;
                st.fetch_token
            };
            let st_c = Rc::clone(&state);
            let apply_c = Rc::clone(&apply_ui);
            let pw = page_w.clone();
            ctx.client().request(
                "integrations_status",
                Map::new(),
                None,
                None,
                Some(Box::new(move |resp: Response| {
                    if pw.upgrade().is_none() || st_c.borrow().fetch_token != tok {
                        return;
                    }
                    if resp.ok {
                        st_c.borrow_mut().daemon = parse_daemon_snapshot(&resp);
                        apply_c(sync_inputs);
                    }
                })),
            );
        })
    };

    // --- サマリーカードクリックでスクロール ---
    {
        let scr = sc.scroller.clone();
        let target = sp_card.clone();
        sp_sum_btn.connect_clicked(move |_| scroll_to_widget(&scr, target.upcast_ref()));
    }
    {
        let scr = sc.scroller.clone();
        let target = yt_card.clone();
        yt_sum_btn.connect_clicked(move |_| scroll_to_widget(&scr, target.upcast_ref()));
    }
    {
        let ra = Rc::clone(&refresh_all);
        let sp_fb = sp_acc_feedback.clone();
        let sol_fb = sol_feedback.clone();
        let yt_cfb = yt_cookie_feedback.clone();
        let yt_afb = yt_acc_feedback.clone();
        refresh_btn.connect_clicked(move |_| {
            show_feedback(&sp_fb, "", "info");
            show_feedback(&sol_fb, "", "info");
            show_feedback(&yt_cfb, "", "info");
            show_feedback(&yt_afb, "", "info");
            ra(true);
        });
    }

    // =========================================================================
    // Spotify ステップ 1 イベント
    // =========================================================================
    let start_spotify_login = {
        let ctx = ctx.clone();
        let state = Rc::clone(&state);
        let apply_ui = Rc::clone(&apply_ui);
        let refresh_all = Rc::clone(&refresh_all);
        let fb = sp_acc_feedback.clone();
        let busy_lbl = sp_acc_busy_lbl.clone();
        let pw = sc.page.downgrade();
        Rc::new(move || {
            if !ctx.store().connected() || !ctx.store().supports("spotify_connect") {
                show_feedback(&fb, "cliamp に接続されていないか、更新が必要です。", "err");
                return;
            }
            {
                let mut st = state.borrow_mut();
                if st.sp_oauth_busy {
                    return;
                }
                st.sp_oauth_busy = true;
            }
            busy_lbl.set_text("ブラウザで Spotify のログインを完了してください…");
            show_feedback(&fb, "", "info");
            apply_ui(false);

            let st_c = Rc::clone(&state);
            let apply_c = Rc::clone(&apply_ui);
            let ra_c = Rc::clone(&refresh_all);
            let ctx_c = ctx.clone();
            let fb_w = fb.downgrade();
            let pw_c = pw.clone();
            ctx.client().request(
                "spotify_connect",
                Map::new(),
                None,
                None,
                Some(Box::new(move |resp: Response| {
                    st_c.borrow_mut().sp_oauth_busy = false;
                    if resp.ok {
                        let summary = format_spotify_account_result(&resp.data);
                        ctx_c.catalog().session_changed("spotify");
                        ctx_c.emit_account_playlists_changed("spotify");
                        ctx_c.emit_integrations_changed();
                        if pw_c.upgrade().is_some() {
                            if let Some(f) = fb_w.upgrade() {
                                show_feedback(&f, &format!("連携しました: {summary}"), "ok");
                            }
                            apply_c(false);
                            ra_c(false);
                        }
                    } else if pw_c.upgrade().is_some() {
                        if let Some(f) = fb_w.upgrade() {
                            let kind = if resp.error.contains("キャンセル") {
                                "warn"
                            } else {
                                "err"
                            };
                            show_feedback(&f, &resp.message(), kind);
                        }
                        apply_c(false);
                        ra_c(false);
                    }
                })),
            );
        })
    };

    {
        let go = Rc::clone(&start_spotify_login);
        sp_login_btn.connect_clicked(move |_| go());
    }
    {
        let go = Rc::clone(&start_spotify_login);
        sp_relogin_btn.connect_clicked(move |_| go());
    }
    {
        let ctx = ctx.clone();
        sp_acc_cancel_btn.connect_clicked(move |_| {
            ctx.client().request("spotify_cancel_connect", Map::new(), None, None, None);
        });
    }
    {
        let ctx = ctx.clone();
        let state = Rc::clone(&state);
        let apply_ui = Rc::clone(&apply_ui);
        let fb = sp_acc_feedback.clone();
        let pw = sc.page.downgrade();
        sp_test_btn.connect_clicked(move |_| {
            if !ctx.store().connected() || !ctx.store().supports("spotify_test") {
                return;
            }
            state.borrow_mut().sp_test_busy = true;
            show_feedback(&fb, "Spotify との接続をテストしています…", "info");
            apply_ui(false);

            let st_c = Rc::clone(&state);
            let apply_c = Rc::clone(&apply_ui);
            let fb_w = fb.downgrade();
            let pw_c = pw.clone();
            ctx.client().request(
                "spotify_test",
                Map::new(),
                None,
                None,
                Some(Box::new(move |resp: Response| {
                    st_c.borrow_mut().sp_test_busy = false;
                    if pw_c.upgrade().is_none() {
                        return;
                    }
                    if let Some(f) = fb_w.upgrade() {
                        if resp.ok {
                            let summary = format_spotify_account_result(&resp.data);
                            show_feedback(&f, &format!("接続正常 · {summary}"), "ok");
                        } else {
                            show_feedback(&f, &resp.message(), "err");
                        }
                    }
                    apply_c(false);
                })),
            );
        });
    }
    {
        let ctx = ctx.clone();
        let apply_ui = Rc::clone(&apply_ui);
        let refresh_all = Rc::clone(&refresh_all);
        let fb = sp_acc_feedback.clone();
        let pw = sc.page.downgrade();
        sp_disconnect_btn.connect_clicked(move |_| {
            let ctx2 = ctx.clone();
            let apply2 = Rc::clone(&apply_ui);
            let ra2 = Rc::clone(&refresh_all);
            let fb_w = fb.downgrade();
            let pw_c = pw.clone();
            confirm_action(
                &ctx,
                "Spotify アカウントの連携を解除しますか？",
                "この PC に保存されている Spotify のログイン情報を削除します。取り込んだプレイリストはそのまま残ります。",
                "解除する",
                move || {
                    let ctx3 = ctx2.clone();
                    let apply3 = Rc::clone(&apply2);
                    let ra3 = Rc::clone(&ra2);
                    let fb_w2 = fb_w.clone();
                    let pw_c2 = pw_c.clone();
                    ctx2.client().request(
                        "spotify_disconnect",
                        Map::new(),
                        None,
                        None,
                        Some(Box::new(move |resp: Response| {
                            if resp.ok {
                                ctx3.catalog().session_changed("spotify");
                                ctx3.emit_account_playlists_changed("spotify");
                                ctx3.emit_integrations_changed();
                                if pw_c2.upgrade().is_some() {
                                    if let Some(f) = fb_w2.upgrade() {
                                        show_feedback(&f, "Spotify の連携を解除しました。", "info");
                                    }
                                    apply3(false);
                                    ra3(false);
                                }
                            } else if pw_c2.upgrade().is_some() {
                                if let Some(f) = fb_w2.upgrade() {
                                    show_feedback(&f, &resp.message(), "err");
                                }
                            }
                        })),
                    );
                },
            );
        });
    }
    {
        let ctx = ctx.clone();
        let state = Rc::clone(&state);
        sp_copy_redir_btn.connect_clicked(move |_| {
            let uri = state.borrow().daemon.spotify_redirect_uri.clone();
            ctx.copy_text(&uri, Some("Redirect URI をコピーしました"));
        });
    }
    {
        let ctx = ctx.clone();
        let state = Rc::clone(&state);
        let apply_ui = Rc::clone(&apply_ui);
        let cid_entry = sp_cid_entry.clone();
        let fb = sp_acc_feedback.clone();
        let pw = sc.page.downgrade();
        sp_cid_save_btn.connect_clicked(move |_| {
            let mut fields = Map::new();
            let cid = cid_entry.text().trim().to_string();
            fields.insert("client_id".into(), Value::String(cid));
            let st_c = Rc::clone(&state);
            let apply_c = Rc::clone(&apply_ui);
            let ctx_c = ctx.clone();
            let fb_w = fb.downgrade();
            let pw_c = pw.clone();
            ctx.client().request(
                "integrations_set",
                fields,
                None,
                None,
                Some(Box::new(move |resp: Response| {
                    if resp.ok {
                        st_c.borrow_mut().daemon = parse_daemon_snapshot(&resp);
                        ctx_c.catalog().session_changed("spotify");
                        ctx_c.emit_integrations_changed();
                        if pw_c.upgrade().is_some() {
                            if let Some(f) = fb_w.upgrade() {
                                show_feedback(
                                    &f,
                                    "Client ID を保存しました。反映のため「再ログイン」をお試しください。",
                                    "ok",
                                );
                            }
                            apply_c(true);
                        }
                    } else if pw_c.upgrade().is_some() {
                        if let Some(f) = fb_w.upgrade() {
                            show_feedback(&f, &resp.message(), "err");
                        }
                    }
                })),
            );
        });
    }
    {
        let ctx = ctx.clone();
        let state = Rc::clone(&state);
        let apply_ui = Rc::clone(&apply_ui);
        let fb = sp_acc_feedback.clone();
        let pw = sc.page.downgrade();
        sp_cid_reset_btn.connect_clicked(move |_| {
            let mut fields = Map::new();
            fields.insert("reset_client_id".into(), Value::Bool(true));
            let st_c = Rc::clone(&state);
            let apply_c = Rc::clone(&apply_ui);
            let ctx_c = ctx.clone();
            let fb_w = fb.downgrade();
            let pw_c = pw.clone();
            ctx.client().request(
                "integrations_set",
                fields,
                None,
                None,
                Some(Box::new(move |resp: Response| {
                    if resp.ok {
                        st_c.borrow_mut().daemon = parse_daemon_snapshot(&resp);
                        ctx_c.catalog().session_changed("spotify");
                        ctx_c.emit_integrations_changed();
                        if pw_c.upgrade().is_some() {
                            if let Some(f) = fb_w.upgrade() {
                                show_feedback(&f, "Client ID を標準設定に戻しました。", "ok");
                            }
                            apply_c(true);
                        }
                    } else if pw_c.upgrade().is_some() {
                        if let Some(f) = fb_w.upgrade() {
                            show_feedback(&f, &resp.message(), "err");
                        }
                    }
                })),
            );
        });
    }

    // =========================================================================
    // Spotify ステップ 2 イベント (Soloist)
    // =========================================================================
    {
        let ctx = ctx.clone();
        let state = Rc::clone(&state);
        let apply_ui = Rc::clone(&apply_ui);
        let refresh_all = Rc::clone(&refresh_all);
        let key_entry = sol_key_entry.clone();
        let busy_lbl = sol_busy_lbl.clone();
        let fb = sol_feedback.clone();
        let pw = sc.page.downgrade();

        let start_soloist = move || {
            let key_text = key_entry.text().trim().to_string();
            let cur_sol = soloist_setup::status();
            if key_text.is_empty() && !cur_sol.has_api_key {
                show_feedback(
                    &fb,
                    "Spotify for Developers で発行した Soloist API キーを入力してください。",
                    "warn",
                );
                key_entry.grab_focus();
                return;
            }
            {
                let mut st = state.borrow_mut();
                if st.sol_busy {
                    return;
                }
                st.sol_busy = true;
            }
            busy_lbl.set_text("現在の再生セッションを確認しています…");
            show_feedback(&fb, "", "info");
            apply_ui(false);

            let ctx_c = ctx.clone();
            let st_c = Rc::clone(&state);
            let apply_c = Rc::clone(&apply_ui);
            let ra_c = Rc::clone(&refresh_all);
            let bl_w = busy_lbl.downgrade();
            let fb_w = fb.downgrade();
            let ke_w = key_entry.downgrade();
            let pw_c = pw.clone();

            release_soloist_then(&ctx, move || {
                let st_done = Rc::clone(&st_c);
                let apply_done = Rc::clone(&apply_c);
                let ra_done = Rc::clone(&ra_c);
                let ctx_done = ctx_c.clone();
                let fb_done = fb_w.clone();
                let ke_done = ke_w.clone();
                let pw_done = pw_c.clone();
                let bl_prog = bl_w.clone();

                let handle = soloist_setup::start_setup_async(
                    key_text,
                    move |step| {
                        let Some(bl) = bl_prog.upgrade() else {
                            return;
                        };
                        match step {
                            SetupProgress::Installing => {
                                bl.set_text("Spotify Soloist をダウンロード・導入しています…");
                            }
                            SetupProgress::SavingKey => {
                                bl.set_text("API キーを安全に保存しています…");
                            }
                            SetupProgress::WaitingForPair => {
                                bl.set_text("ペアリング待機中… 同じ Wi-Fi / LAN のスマホや PC の公式 Spotify アプリで「デバイスに接続」→「ミュージック」を選んでください");
                            }
                        }
                    },
                    move |res| {
                        {
                            let mut st = st_done.borrow_mut();
                            st.sol_busy = false;
                            st.sol_handle = None;
                        }
                        match res {
                            Ok(()) => {
                                ctx_done.catalog().session_changed("spotify");
                                ctx_done.emit_account_playlists_changed("spotify");
                                ctx_done.emit_integrations_changed();
                                if pw_done.upgrade().is_some() {
                                    if let Some(ke) = ke_done.upgrade() {
                                        ke.set_text("");
                                    }
                                    if let Some(f) = fb_done.upgrade() {
                                        show_feedback(
                                            &f,
                                            "Spotify 音声再生（Soloist）のペアリングが完了しました。",
                                            "ok",
                                        );
                                    }
                                    apply_done(false);
                                    ra_done(false);
                                }
                            }
                            Err(msg) => {
                                if pw_done.upgrade().is_some() {
                                    if let Some(f) = fb_done.upgrade() {
                                        let kind = if msg.contains("キャンセル") {
                                            "warn"
                                        } else {
                                            "err"
                                        };
                                        show_feedback(&f, &msg, kind);
                                    }
                                    apply_done(false);
                                    ra_done(false);
                                }
                            }
                        }
                    },
                );
                st_c.borrow_mut().sol_handle = Some(handle);
            });
        };

        let s1 = start_soloist.clone();
        sol_setup_btn.connect_clicked(move |_| s1());
        sol_key_entry.connect_activate(move |_| start_soloist());
    }
    {
        let ctx = ctx.clone();
        let state = Rc::clone(&state);
        let apply_ui = Rc::clone(&apply_ui);
        let refresh_all = Rc::clone(&refresh_all);
        let busy_lbl = sol_busy_lbl.clone();
        let fb = sol_feedback.clone();
        let pw = sc.page.downgrade();

        sol_update_btn.connect_clicked(move |_| {
            {
                let mut st = state.borrow_mut();
                if st.sol_busy {
                    return;
                }
                st.sol_busy = true;
            }
            busy_lbl.set_text("Spotify Soloist の最新版をダウンロード・更新しています…");
            show_feedback(&fb, "", "info");
            apply_ui(false);

            let ctx_c = ctx.clone();
            let st_c = Rc::clone(&state);
            let apply_c = Rc::clone(&apply_ui);
            let ra_c = Rc::clone(&refresh_all);
            let fb_w = fb.downgrade();
            let pw_c = pw.clone();

            release_soloist_then(&ctx, move || {
                let st_done = Rc::clone(&st_c);
                let apply_done = Rc::clone(&apply_c);
                let ra_done = Rc::clone(&ra_c);
                let ctx_done = ctx_c.clone();
                let fb_done = fb_w.clone();
                let pw_done = pw_c.clone();

                let handle = soloist_setup::start_update_async(move |res| {
                    {
                        let mut st = st_done.borrow_mut();
                        st.sol_busy = false;
                        st.sol_handle = None;
                    }
                    match res {
                        Ok(ver) => {
                            ctx_done.catalog().session_changed("spotify");
                            ctx_done.emit_integrations_changed();
                            if pw_done.upgrade().is_some() {
                                if let Some(f) = fb_done.upgrade() {
                                    let msg = match ver {
                                        Some(v) => format!("Spotify Soloist を最新版 ({v}) に更新しました。"),
                                        None => "Spotify Soloist を最新版に更新しました。".to_string(),
                                    };
                                    show_feedback(&f, &msg, "ok");
                                }
                                apply_done(false);
                                ra_done(false);
                            }
                        }
                        Err(msg) => {
                            if pw_done.upgrade().is_some() {
                                if let Some(f) = fb_done.upgrade() {
                                    let kind = if msg.contains("キャンセル") {
                                        "warn"
                                    } else {
                                        "err"
                                    };
                                    show_feedback(&f, &msg, kind);
                                }
                                apply_done(false);
                                ra_done(false);
                            }
                        }
                    }
                });
                st_c.borrow_mut().sol_handle = Some(handle);
            });
        });
    }
    {
        let state = Rc::clone(&state);
        sol_cancel_btn.connect_clicked(move |_| {
            if let Some(ref h) = state.borrow().sol_handle {
                h.cancel();
            }
        });
    }
    {
        let ctx = ctx.clone();
        let apply_ui = Rc::clone(&apply_ui);
        let refresh_all = Rc::clone(&refresh_all);
        let fb = sol_feedback.clone();
        let pw = sc.page.downgrade();
        sol_unpair_btn.connect_clicked(move |_| {
            let ctx2 = ctx.clone();
            let apply2 = Rc::clone(&apply_ui);
            let ra2 = Rc::clone(&refresh_all);
            let fb_w = fb.downgrade();
            let pw_c = pw.clone();
            confirm_action(
                &ctx,
                "Spotify Soloist のペアリングを解除しますか？",
                "Spotify Connect との接続状態を解除します（API キーの登録もリセットする場合は、再度入力してください）。",
                "解除する",
                move || {
                    let ctx3 = ctx2.clone();
                    let apply3 = Rc::clone(&apply2);
                    let ra3 = Rc::clone(&ra2);
                    let fb_w2 = fb_w.clone();
                    let pw_c2 = pw_c.clone();
                    release_soloist_then(&ctx2, move || {
                        let res = soloist_setup::unpair(false);
                        ctx3.catalog().session_changed("spotify");
                        ctx3.emit_integrations_changed();
                        if pw_c2.upgrade().is_some() {
                            if let Some(f) = fb_w2.upgrade() {
                                match res {
                                    Ok(()) => show_feedback(&f, "ペアリングを解除しました。", "info"),
                                    Err(e) => show_feedback(&f, &e, "err"),
                                }
                            }
                            apply3(false);
                            ra3(false);
                        }
                    });
                },
            );
        });
    }

    // =========================================================================
    // Spotify ステップ 3 イベント (取り込み・同期)
    // =========================================================================
    {
        let ctx = ctx.clone();
        sp_import_btn.connect_clicked(move |_| ctx.open_spotify_import(""));
    }
    {
        let ctx = ctx.clone();
        sp_sync_now_btn.connect_clicked(move |_| ctx.trigger_sync_all_with_toast());
    }

    // =========================================================================
    // YouTube Music パート 1 イベント (Cookie)
    // =========================================================================
    {
        let state = Rc::clone(&state);
        let opts = Rc::clone(&browser_options);
        let custom_e = yt_custom_entry.clone();
        let detail_lbl = yt_browser_detail.clone();
        yt_browser_dd.connect_selected_notify(move |dd| {
            if state.borrow().syncing.get() {
                return;
            }
            let idx = dd.selected() as usize;
            if let Some(opt) = opts.get(idx) {
                custom_e.set_visible(false);
                detail_lbl.set_text(&opt.detail);
            } else {
                custom_e.set_visible(true);
                detail_lbl.set_text("yt-dlp --cookies-from-browser に渡す形式を入力してください");
            }
        });
    }
    {
        let ctx = ctx.clone();
        let state = Rc::clone(&state);
        let apply_ui = Rc::clone(&apply_ui);
        let opts = Rc::clone(&browser_options);
        let dd = yt_browser_dd.clone();
        let custom_e = yt_custom_entry.clone();
        let fb = yt_cookie_feedback.clone();
        let pw = sc.page.downgrade();
        yt_cookie_save_btn.connect_clicked(move |_| {
            let spec = selected_cookies_spec(&dd, &custom_e, &opts);
            let mut fields = Map::new();
            fields.insert("cookies_from".into(), Value::String(spec));
            let st_c = Rc::clone(&state);
            let apply_c = Rc::clone(&apply_ui);
            let ctx_c = ctx.clone();
            let fb_w = fb.downgrade();
            let pw_c = pw.clone();
            ctx.client().request(
                "integrations_set",
                fields,
                None,
                None,
                Some(Box::new(move |resp: Response| {
                    if resp.ok {
                        st_c.borrow_mut().daemon = parse_daemon_snapshot(&resp);
                        ctx_c.catalog().invalidate(Some("ytmusic"));
                        ctx_c.catalog().invalidate(Some("youtube"));
                        ctx_c.emit_integrations_changed();
                        if pw_c.upgrade().is_some() {
                            if let Some(f) = fb_w.upgrade() {
                                show_feedback(
                                    &f,
                                    "ブラウザ設定を保存しました（すぐに再生に反映されます）。",
                                    "ok",
                                );
                            }
                            apply_c(true);
                        }
                    } else if pw_c.upgrade().is_some() {
                        if let Some(f) = fb_w.upgrade() {
                            show_feedback(&f, &resp.message(), "err");
                        }
                    }
                })),
            );
        });
    }
    {
        let ctx = ctx.clone();
        let state = Rc::clone(&state);
        let apply_ui = Rc::clone(&apply_ui);
        let opts = Rc::clone(&browser_options);
        let dd = yt_browser_dd.clone();
        let custom_e = yt_custom_entry.clone();
        let fb = yt_cookie_feedback.clone();
        let pw = sc.page.downgrade();
        yt_cookie_test_btn.connect_clicked(move |_| {
            if !ctx.store().connected() || !ctx.store().supports("ytmusic_test_cookies") {
                return;
            }
            let spec = selected_cookies_spec(&dd, &custom_e, &opts);
            let mut fields = Map::new();
            fields.insert("cookies_from".into(), Value::String(spec));
            state.borrow_mut().yt_cookie_busy = true;
            show_feedback(&fb, "", "info");
            apply_ui(false);

            let st_c = Rc::clone(&state);
            let apply_c = Rc::clone(&apply_ui);
            let fb_w = fb.downgrade();
            let pw_c = pw.clone();
            ctx.client().request(
                "ytmusic_test_cookies",
                fields,
                None,
                None,
                Some(Box::new(move |resp: Response| {
                    st_c.borrow_mut().yt_cookie_busy = false;
                    if pw_c.upgrade().is_none() {
                        return;
                    }
                    if let Some(f) = fb_w.upgrade() {
                        if resp.ok {
                            let msg = resp
                                .data
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("接続テストに成功しました");
                            show_feedback(&f, msg, "ok");
                        } else {
                            show_feedback(&f, &resp.message(), "err");
                        }
                    }
                    apply_c(false);
                })),
            );
        });
    }

    // =========================================================================
    // YouTube Music パート 2 イベント (Google アカウント)
    // =========================================================================
    let begin_yt_auth = {
        let ctx = ctx.clone();
        let state = Rc::clone(&state);
        let apply_ui = Rc::clone(&apply_ui);
        let busy_lbl = yt_acc_busy_lbl.clone();
        let fb = yt_acc_feedback.clone();
        let guide_exp = yt_guide_expander.clone();
        let pw = sc.page.downgrade();

        Rc::new(
            move |busy_text: &str,
                  work: Box<
                dyn FnOnce(Arc<AtomicBool>) -> Result<youtube_account::AccountStatus, String>
                    + Send,
            >| {
                let cancel = Arc::new(AtomicBool::new(false));
                {
                    let mut st = state.borrow_mut();
                    if st.yt_oauth_busy {
                        return;
                    }
                    st.yt_oauth_busy = true;
                    st.yt_cancel = Some(Arc::clone(&cancel));
                }
                busy_lbl.set_text(busy_text);
                show_feedback(&fb, "", "info");
                apply_ui(false);

                let st_c = Rc::clone(&state);
                let apply_c = Rc::clone(&apply_ui);
                let ctx_c = ctx.clone();
                let fb_w = fb.downgrade();
                let ge_w = guide_exp.downgrade();
                let pw_c = pw.clone();
                run_in_thread(
                    "yt-oauth-settings",
                    move || work(cancel),
                    move |res| {
                        {
                            let mut st = st_c.borrow_mut();
                            st.yt_oauth_busy = false;
                            st.yt_cancel = None;
                        }
                        match res {
                            Ok(acc) => {
                                ctx_c.refresh_youtube_playlists(true);
                                ctx_c.emit_account_playlists_changed("youtube-account");
                                ctx_c.emit_integrations_changed();
                                if pw_c.upgrade().is_some() {
                                    if let Some(ge) = ge_w.upgrade() {
                                        ge.set_expanded(false);
                                    }
                                    if let Some(f) = fb_w.upgrade() {
                                        let who = if acc.channel_title.is_empty() {
                                            "Google アカウント".to_string()
                                        } else {
                                            acc.channel_title
                                        };
                                        show_feedback(
                                            &f,
                                            &format!("Google アカウントを連携しました: {who}"),
                                            "ok",
                                        );
                                    }
                                    apply_c(false);
                                }
                            }
                            Err(msg) => {
                                if pw_c.upgrade().is_some() {
                                    if let Some(f) = fb_w.upgrade() {
                                        let kind = if msg.contains("キャンセル") {
                                            "warn"
                                        } else {
                                            "err"
                                        };
                                        show_feedback(&f, &msg, kind);
                                    }
                                    apply_c(false);
                                }
                            }
                        }
                    },
                );
            },
        )
    };

    {
        let ctx = ctx.clone();
        let begin = Rc::clone(&begin_yt_auth);
        let fb = yt_acc_feedback.clone();
        yt_json_btn.connect_clicked(move |_| {
            let dialog = gtk::FileDialog::builder()
                .title("Google デスクトップ OAuth クライアントの JSON を選択")
                .build();
            let filter = gtk::FileFilter::new();
            filter.set_name(Some("JSON ファイル (*.json)"));
            filter.add_pattern("*.json");
            let filters = gio::ListStore::new::<gtk::FileFilter>();
            filters.append(&filter);
            dialog.set_filters(Some(&filters));

            let begin_c = Rc::clone(&begin);
            let fb_w = fb.downgrade();
            dialog.open(ctx.window().as_ref(), None::<&gio::Cancellable>, move |res| {
                let file = match res {
                    Ok(f) => f,
                    Err(e) => {
                        if !e.matches(gtk::DialogError::Dismissed) {
                            if let Some(f) = fb_w.upgrade() {
                                show_feedback(&f, &format!("ファイルを開けませんでした: {e}"), "err");
                            }
                        }
                        return;
                    }
                };
                let Some(path) = file.path() else { return };
                begin_c(
                    "ブラウザで Google アカウントの許可を完了してください…",
                    Box::new(move |cancel| {
                        youtube_account::authorize_from_file(&path, Some(cancel))
                            .map_err(|e| e.message)
                    }),
                );
            });
        });
    }
    {
        let begin = Rc::clone(&begin_yt_auth);
        yt_saved_login_btn.connect_clicked(move |_| {
            begin(
                "保存済みのクライアント設定でブラウザ認証を開いています…",
                Box::new(|cancel| {
                    youtube_account::authorize_saved(Some(cancel)).map_err(|e| e.message)
                }),
            );
        });
    }
    {
        let begin = Rc::clone(&begin_yt_auth);
        let cid_e = yt_cid_entry.clone();
        let csec_e = yt_csec_entry.clone();
        let fb = yt_acc_feedback.clone();
        yt_manual_login_btn.connect_clicked(move |_| {
            let cid = cid_e.text().trim().to_string();
            let csec = csec_e.text().trim().to_string();
            if cid.is_empty() || csec.is_empty() {
                show_feedback(
                    &fb,
                    "クライアント ID とクライアント シークレットを両方入力してください。",
                    "warn",
                );
                return;
            }
            begin(
                "ブラウザで Google アカウントの許可を完了してください…",
                Box::new(move |cancel| {
                    youtube_account::authorize_with_client(&cid, &csec, Some(cancel))
                        .map_err(|e| e.message)
                }),
            );
        });
    }
    {
        let state = Rc::clone(&state);
        yt_acc_cancel_btn.connect_clicked(move |_| {
            if let Some(ref flag) = state.borrow().yt_cancel {
                flag.store(true, Ordering::SeqCst);
            }
        });
    }
    {
        let ctx = ctx.clone();
        let fb = yt_acc_feedback.clone();
        let test_btn = yt_test_btn.clone();
        let pw = sc.page.downgrade();
        yt_test_btn.connect_clicked(move |_| {
            test_btn.set_sensitive(false);
            show_feedback(&fb, "Google アカウントとの接続をテストしています…", "info");
            let ctx_c = ctx.clone();
            let fb_w = fb.downgrade();
            let tb_w = test_btn.downgrade();
            let pw_c = pw.clone();
            run_in_thread(
                "yt-test-conn",
                youtube_account::test_connection,
                move |res| {
                    if let Some(tb) = tb_w.upgrade() {
                        tb.set_sensitive(true);
                    }
                    if pw_c.upgrade().is_none() {
                        return;
                    }
                    match res {
                        Ok((acc, pl_count)) => {
                            ctx_c.refresh_youtube_playlists(true);
                            ctx_c.emit_integrations_changed();
                            if let Some(f) = fb_w.upgrade() {
                                let ch = if acc.channel_title.is_empty() {
                                    "YouTube チャンネル".to_string()
                                } else {
                                    acc.channel_title
                                };
                                show_feedback(
                                    &f,
                                    &format!("接続正常 · {ch} · マイプレイリスト: {pl_count} 件"),
                                    "ok",
                                );
                            }
                        }
                        Err(e) => {
                            if let Some(f) = fb_w.upgrade() {
                                show_feedback(&f, &e.message, "err");
                            }
                        }
                    }
                },
            );
        });
    }
    {
        let ctx = ctx.clone();
        let apply_ui = Rc::clone(&apply_ui);
        let fb = yt_acc_feedback.clone();
        let guide_exp = yt_guide_expander.clone();
        let pw = sc.page.downgrade();
        yt_disconnect_btn.connect_clicked(move |_| {
            let ctx2 = ctx.clone();
            let apply2 = Rc::clone(&apply_ui);
            let fb_w = fb.downgrade();
            let ge_w = guide_exp.downgrade();
            let pw_c = pw.clone();
            confirm_action(
                &ctx,
                "Google アカウントの連携を解除しますか？",
                "この PC に保存されている Google の認証情報とクライアント設定を削除します。",
                "解除する",
                move || {
                    let res = youtube_account::disconnect();
                    ctx2.refresh_youtube_playlists(true);
                    ctx2.emit_account_playlists_changed("youtube-account");
                    ctx2.emit_integrations_changed();
                    if pw_c.upgrade().is_some() {
                        if let Some(ge) = ge_w.upgrade() {
                            ge.set_expanded(true);
                        }
                        if let Some(f) = fb_w.upgrade() {
                            match res {
                                Ok(()) => show_feedback(
                                    &f,
                                    "Google アカウントの連携を解除しました。",
                                    "info",
                                ),
                                Err(e) => show_feedback(&f, &e.message, "err"),
                            }
                        }
                        apply2(false);
                    }
                },
            );
        });
    }

    // --- 外部イベント購読 ---
    {
        let ra = Rc::clone(&refresh_all);
        let pw = sc.page.downgrade();
        ctx.store().connect_connection_changed(move || {
            if pw.upgrade().is_some() {
                ra(true);
            }
        });
    }
    {
        let apply_c = Rc::clone(&apply_ui);
        let pw = sc.page.downgrade();
        ctx.connect_local_playlists_changed(move || {
            if pw.upgrade().is_some() {
                apply_c(false);
            }
        });
    }
    {
        let apply_c = Rc::clone(&apply_ui);
        let pw = sc.page.downgrade();
        ctx.connect_integrations_changed(move || {
            if pw.upgrade().is_some() {
                apply_c(false);
            }
        });
    }

    refresh_all(true);

    {
        let st_unmap = Rc::clone(&state);
        sc.page.connect_unmap(move |_| {
            if let Some(ref h) = st_unmap.borrow().sol_handle {
                h.cancel();
            }
        });
    }

    if focus_service == "ytmusic" {
        let scr_w = sc.scroller.downgrade();
        let target_w = yt_card.downgrade();
        glib::idle_add_local_once(move || {
            if let (Some(scr), Some(target)) = (scr_w.upgrade(), target_w.upgrade()) {
                scroll_to_widget(&scr, target.upcast_ref());
            }
        });
    }

    sc.page
}
