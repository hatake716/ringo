//! AI 共有記憶 (`agent-memory-manager`) の GitHub 連携専用設定画面と進捗計算。

use std::cell::Cell;
use std::path::Path;
use std::process::{Command, Stdio};

use adw::prelude::*;
use app_common::{make_box, make_label};
use chrono::{DateTime, Local};

use crate::github::{GitHubBackupConfig, GitHubEnvInfo, GitHubSyncStatus, WatcherServiceState};
use crate::store::MemoryStore;
use crate::window::{make_form_entry, make_metric_tile, make_settings_section_header};

const TERMINAL_BIN: &str = "/run/current-system/sw/bin/ringo-terminal";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StepState {
    Done,
    Current,
    Warn,
    Pending,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GitHubGuideSummary {
    pub overall_badge_text: String,
    pub overall_badge_class: &'static str,
    pub headline: String,
    pub step1_state: StepState,
    pub step1_badge: String,
    pub step2_state: StepState,
    pub step2_badge: String,
    pub step3_state: StepState,
    pub step3_badge: String,
    pub all_done: bool,
    pub public_repo_warning: bool,
    pub can_sync: bool,
    pub web_url: Option<String>,
}

/// 現在の設定・同期状態・環境診断から専用画面のステップ進捗と表示文言を導出する。
pub(crate) fn compute_guide_summary(
    config_exists: bool,
    cfg: &GitHubBackupConfig,
    cfg_err: Option<&str>,
    status: &GitHubSyncStatus,
    env: Option<&GitHubEnvInfo>,
) -> GitHubGuideSummary {
    let repo_trimmed = cfg.repo.trim();
    let repo_empty = repo_trimmed.is_empty();
    let public_repo_warning = env.and_then(|e| e.repo_is_private) == Some(false);

    let (step1_state, step1_badge) = match env {
        None => (
            if config_exists || !repo_empty {
                StepState::Pending
            } else {
                StepState::Current
            },
            "確認中…".to_string(),
        ),
        Some(e) if !e.git_available => (StepState::Warn, "git 未検出".to_string()),
        Some(e) if e.gh_authenticated => {
            let user = if e.gh_user.trim().is_empty() {
                "認証済み".to_string()
            } else {
                format!("認証済み (@{})", e.gh_user.trim())
            };
            (StepState::Done, user)
        }
        Some(_) => (StepState::Current, "未ログイン".to_string()),
    };

    let (step2_state, step2_badge) = if public_repo_warning {
        (StepState::Warn, "Public 警告".to_string())
    } else if !repo_empty {
        if env.and_then(|e| e.repo_is_private) == Some(true) {
            (StepState::Done, "Private (安全)".to_string())
        } else {
            (StepState::Done, "設定済み".to_string())
        }
    } else if step1_state == StepState::Done {
        (StepState::Current, "ここで操作".to_string())
    } else {
        (StepState::Pending, "待機中".to_string())
    };

    let synced_ok = config_exists
        && cfg.enabled
        && matches!(status.last_status.as_str(), "ok" | "noop")
        && status.pending_commits == 0;

    let (step3_state, step3_badge) = if let Some(_err) = cfg_err {
        (StepState::Warn, "設定エラー".to_string())
    } else if config_exists && !cfg.enabled {
        (StepState::Warn, "停止中".to_string())
    } else if status.last_status == "error" {
        (StepState::Warn, "エラー".to_string())
    } else if config_exists && cfg.enabled && status.pending_commits > 0 {
        (StepState::Warn, "未送信あり".to_string())
    } else if synced_ok {
        (
            StepState::Done,
            if cfg.auto_backup {
                "自動同期 ON".to_string()
            } else {
                "有効 (手動)".to_string()
            },
        )
    } else if matches!(step2_state, StepState::Done | StepState::Warn) {
        (StepState::Current, "ここで操作".to_string())
    } else {
        (StepState::Pending, "待機中".to_string())
    };

    let (overall_badge_text, overall_badge_class, headline) = if let Some(err) = cfg_err {
        (
            "設定エラー".to_string(),
            "project",
            format!("設定ファイルに問題があります: {err}"),
        )
    } else if !config_exists {
        if repo_empty {
            let msg = match (step1_state, step2_state) {
                (StepState::Current, _) => {
                    "ステップ 1 から順番にボタンをクリックするだけで GitHub 自動バックアップを開始できます。"
                }
                (_, StepState::Current) => {
                    "GitHub にログイン済みです。ステップ 2 でバックアップ先リポジトリを作成または選択してください。"
                }
                _ => "画面のステップ 1 → 2 → 3 を順に進めて、AI 記憶の自動バックアップを始めましょう。",
            };
            ("未設定".to_string(), "", msg.to_string())
        } else {
            (
                "設定未保存".to_string(),
                "warn",
                "ステップ 3 の「設定を保存して今すぐバックアップ」を押すと連携が始まります。".to_string(),
            )
        }
    } else if !cfg.enabled {
        (
            "一時停止中".to_string(),
            "warn",
            format!(
                "バックアップは一時停止中です（保存先: {}）。ステップ 3 で有効に戻せます。",
                if repo_empty { "未指定" } else { repo_trimmed }
            ),
        )
    } else if status.last_status == "error" {
        (
            "同期エラー".to_string(),
            "project",
            if status.last_error.is_empty() {
                "直近の同期でエラーが発生しました。下のログや接続状態を確認してください。".to_string()
            } else {
                format!("直近の同期に失敗しました: {}", status.last_error)
            },
        )
    } else if status.pending_commits > 0 {
        (
            "未送信あり".to_string(),
            "warn",
            format!(
                "ローカルに未送信の変更が {} 件あります。「今すぐバックアップ」でプッシュできます。",
                status.pending_commits
            ),
        )
    } else if matches!(status.last_status.as_str(), "ok" | "noop") {
        if public_repo_warning {
            (
                "同期済み (Public 注意)".to_string(),
                "warn",
                format!(
                    "{repo_trimmed} ({}) は公開 (Public) リポジトリです。Private リポジトリへの切り替えを推奨します。",
                    cfg.branch
                ),
            )
        } else if cfg.auto_backup {
            (
                "自動バックアップ稼働中".to_string(),
                "shared",
                format!(
                    "{repo_trimmed} ({}) へ記憶を更新するたびに自動バックアップします。",
                    cfg.branch
                ),
            )
        } else {
            (
                "連携済み (手動同期)".to_string(),
                "shared",
                format!(
                    "{repo_trimmed} ({}) と連携中です（「今すぐバックアップ」または Ctrl+Shift+B で同期）。",
                    cfg.branch
                ),
            )
        }
    } else {
        (
            "初回同期待ち".to_string(),
            "warn",
            "ステップ 3 の「設定を保存して今すぐバックアップ」を押して初回バックアップを実行してください。"
                .to_string(),
        )
    };

    let all_done = step1_state == StepState::Done
        && step2_state == StepState::Done
        && step3_state == StepState::Done;
    let can_sync = cfg_err.is_none() && !repo_empty;
    let web_url = env
        .and_then(|e| e.repo_web_url.clone())
        .or_else(|| crate::github::repo_web_url(repo_trimmed));

    GitHubGuideSummary {
        overall_badge_text,
        overall_badge_class,
        headline,
        step1_state,
        step1_badge,
        step2_state,
        step2_badge,
        step3_state,
        step3_badge,
        all_done,
        public_repo_warning,
        can_sync,
        web_url,
    }
}

/// RFC3339 時刻文字列をローカル時刻の表示用フォーマットに変換する。
pub(crate) fn format_sync_time_local(iso: &str) -> String {
    let trimmed = iso.trim();
    if trimmed.is_empty() {
        return "未実行".to_string();
    }
    match DateTime::parse_from_rfc3339(trimmed) {
        Ok(dt) => dt
            .with_timezone(&Local)
            .format("%Y-%m-%d %H:%M")
            .to_string(),
        Err(_) => trimmed.to_string(),
    }
}

/// `systemd --user` ウォッチャー状態の表示ラベルと補助説明を返す。
pub(crate) fn watcher_state_labels(state: WatcherServiceState) -> (&'static str, &'static str) {
    match state {
        WatcherServiceState::Active => ("稼働中", "inotify 自動監視有効"),
        WatcherServiceState::PathWaiting => ("待機中", "設定ファイル監視中"),
        WatcherServiceState::Inactive => ("停止中", "systemd ユーザーユニット"),
        WatcherServiceState::NotInstalled => ("未反映", "switch 後に自動有効化"),
        WatcherServiceState::Unknown => ("—", "未確認 / セッション外"),
    }
}

/// Ringo Terminal を開いて `gh auth login --web --clipboard` を対話実行する。
pub(crate) fn launch_gh_login_terminal() -> Result<(), String> {
    let term = if Path::new(TERMINAL_BIN).is_file() {
        TERMINAL_BIN.to_string()
    } else {
        "ringo-terminal".to_string()
    };
    let script = concat!(
        "echo '=== AI 共有記憶: GitHub ログイン (gh auth login) ==='; ",
        "echo '1) ワンタイムコードがクリップボードにコピーされます。'; ",
        "echo '2) ブラウザで github.com を開き、コードを入力して承認してください。'; ",
        "echo '3) 認証後は AI 共有記憶アプリに戻り「接続状態を再確認」を押してください。'; ",
        "echo ''; ",
        "if command -v gh >/dev/null 2>&1; then ",
        "gh auth login --hostname github.com --web --clipboard; ",
        "rc=$?; echo ''; ",
        "if [ \"$rc\" -eq 0 ]; then echo 'GitHub ログインが完了しました。Enter キーで閉じます。'; ",
        "else echo 'ログイン処理が終了しました (code='\"$rc\"')。Enter キーで閉じます。'; fi; ",
        "else echo 'gh コマンドが見つかりません。'; fi; ",
        "read -r _"
    );
    Command::new(&term)
        .args(["-e", "sh", "-c", script])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("端末 ({term}) を起動できませんでした: {e}"))
}

/// GitHub Web URL のみを既定ブラウザで安全に開く。
pub(crate) fn open_github_url(url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    if !trimmed.starts_with("https://github.com/") {
        return Err(format!("GitHub 以外の URL は開けません: {trimmed}"));
    }
    if gio::AppInfo::launch_default_for_uri(trimmed, gio::AppLaunchContext::NONE).is_ok() {
        return Ok(());
    }
    Command::new("xdg-open")
        .arg(trimmed)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("ブラウザで開けませんでした: {e}"))
}

pub(crate) fn copy_text_to_clipboard(text: &str) -> bool {
    if let Some(disp) = gtk::gdk::Display::default() {
        disp.clipboard().set_text(text);
        true
    } else {
        false
    }
}

pub(crate) struct GitHubPageWidgets {
    pub hero_badge: gtk::Label,
    pub hero_subtitle: gtk::Label,
    pub hero_sync_btn: gtk::Button,
    pub hero_open_web_btn: gtk::Button,
    pub pill_step1: gtk::Label,
    pub pill_step2: gtk::Label,
    pub pill_step3: gtk::Label,
    pub intro_box: gtk::Box,

    // Step 1: ログイン・環境確認
    pub step1_card: gtk::Box,
    pub step1_num: gtk::Label,
    pub step1_badge: gtk::Label,
    pub env_git_label: gtk::Label,
    pub env_gh_label: gtk::Label,
    pub env_watcher_label: gtk::Label,
    pub login_btn: gtk::Button,
    pub refresh_env_btn: gtk::Button,

    // Step 2: リポジトリ選択 / 作成
    pub step2_card: gtk::Box,
    pub step2_num: gtk::Label,
    pub step2_badge: gtk::Label,
    pub create_private_btn: gtk::Button,
    pub pick_repo_btn: gtk::Button,
    pub repo_entry: gtk::Entry,
    pub open_web_btn: gtk::Button,
    pub branch_entry: gtk::Entry,
    pub public_warn_box: gtk::Box,

    // Step 3: 範囲・自動同期・開始
    pub step3_card: gtk::Box,
    pub step3_num: gtk::Label,
    pub step3_badge: gtk::Label,
    pub enabled_switch: gtk::Switch,
    pub auto_switch: gtk::Switch,
    pub chk_shared_notes: gtk::CheckButton,
    pub chk_history: gtk::CheckButton,
    pub chk_trash: gtk::CheckButton,
    pub chk_config: gtk::CheckButton,
    pub chk_claude: gtk::CheckButton,
    pub chk_codex: gtk::CheckButton,
    pub chk_antigravity: gtk::CheckButton,
    pub secret_policy_dd: gtk::DropDown,
    pub save_and_sync_btn: gtk::Button,
    pub save_only_btn: gtk::Button,

    // Section 4: 状況・復元・詳細管理
    pub metric_files_val: gtk::Label,
    pub metric_files_sub: gtk::Label,
    pub metric_pending_val: gtk::Label,
    pub metric_pending_sub: gtk::Label,
    pub metric_last_val: gtk::Label,
    pub metric_last_sub: gtk::Label,
    pub metric_watch_val: gtk::Label,
    pub metric_watch_sub: gtk::Label,
    pub sync_now_btn: gtk::Button,
    pub restore_btn: gtk::Button,
    pub log_btn: gtk::Button,
    pub log_sub_label: gtk::Label,
    pub unlink_btn: gtk::Button,
    pub paths_caption_label: gtk::Label,

    // 状態保持
    pub debounce_secs: Cell<u64>,
    pub busy: Cell<bool>,
    pub env_loaded: Cell<bool>,
}

fn make_step_header(
    step_num_text: &str,
    title: &str,
    init_badge: &str,
) -> (gtk::Box, gtk::Label, gtk::Label) {
    let hdr = make_box(false, 10, "mm-gh-step-head");
    let num_lbl = make_label(step_num_text, "mm-gh-step-num", false, false, false);
    num_lbl.set_xalign(0.5);
    num_lbl.set_halign(gtk::Align::Center);
    num_lbl.set_valign(gtk::Align::Center);
    hdr.append(&num_lbl);

    let title_lbl = make_label(title, "mm-settings-row-title", false, false, true);
    title_lbl.set_hexpand(true);
    title_lbl.set_valign(gtk::Align::Center);
    hdr.append(&title_lbl);

    let badge = make_label(init_badge, "mm-badge", false, false, false);
    badge.set_valign(gtk::Align::Center);
    hdr.append(&badge);

    (hdr, num_lbl, badge)
}

pub(crate) fn apply_step_visuals(
    step_digit: &str,
    state: StepState,
    badge_text: &str,
    card: &gtk::Box,
    num_lbl: &gtk::Label,
    badge_lbl: &gtk::Label,
    pill_lbl: &gtk::Label,
    pill_title: &str,
) {
    card.remove_css_class("current");
    for cls in ["done", "current", "warn"] {
        num_lbl.remove_css_class(cls);
        pill_lbl.remove_css_class(cls);
    }
    for cls in ["shared", "warn", "project"] {
        badge_lbl.remove_css_class(cls);
    }

    badge_lbl.set_text(badge_text);
    match state {
        StepState::Done => {
            num_lbl.set_text("✓");
            num_lbl.add_css_class("done");
            badge_lbl.add_css_class("shared");
            pill_lbl.set_text(&format!("✓ {pill_title}"));
            pill_lbl.add_css_class("done");
        }
        StepState::Current => {
            card.add_css_class("current");
            num_lbl.set_text(step_digit);
            num_lbl.add_css_class("current");
            badge_lbl.add_css_class("warn");
            pill_lbl.set_text(pill_title);
            pill_lbl.add_css_class("current");
        }
        StepState::Warn => {
            num_lbl.set_text("!");
            num_lbl.add_css_class("warn");
            badge_lbl.add_css_class("project");
            pill_lbl.set_text(&format!("! {pill_title}"));
            pill_lbl.add_css_class("warn");
        }
        StepState::Pending => {
            num_lbl.set_text(step_digit);
            pill_lbl.set_text(pill_title);
        }
    }
}

pub(crate) fn set_button_emphasis(btn: &gtk::Button, primary: bool) {
    if primary {
        btn.remove_css_class("mm-action");
        btn.add_css_class("mm-primary");
    } else {
        btn.remove_css_class("mm-primary");
        btn.add_css_class("mm-action");
    }
}

/// 専用の「GitHub 連携」設定ページを構築する。
pub(crate) fn build_github_page(store: &MemoryStore) -> (gtk::Widget, GitHubPageWidgets) {
    let sc = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .build();
    sc.add_css_class("mm-settings-scroll");

    let clamp = adw::Clamp::builder()
        .maximum_size(920)
        .tightening_threshold(620)
        .build();
    let page = make_box(true, 18, "mm-settings-page");
    clamp.set_child(Some(&page));
    sc.set_child(Some(&clamp));

    // ---- 1. Hero Summary Card ----
    let hero = make_box(true, 12, "mm-gh-hero");
    let hero_top = make_box(false, 14, "");
    hero_top.set_valign(gtk::Align::Center);

    let hero_icon_wrap = make_box(false, 0, "mm-gh-hero-icon");
    hero_icon_wrap.set_valign(gtk::Align::Center);
    let hero_icon = gtk::Image::from_icon_name("emblem-synchronizing-symbolic");
    hero_icon.set_pixel_size(22);
    hero_icon.set_halign(gtk::Align::Center);
    hero_icon.set_valign(gtk::Align::Center);
    hero_icon.set_hexpand(true);
    hero_icon_wrap.append(&hero_icon);
    hero_top.append(&hero_icon_wrap);

    let hero_mid = make_box(true, 4, "");
    hero_mid.set_hexpand(true);
    hero_mid.set_valign(gtk::Align::Center);
    let hero_title_row = make_box(false, 8, "");
    hero_title_row.append(&make_label(
        "GitHub 自動バックアップ",
        "mm-gh-hero-title",
        false,
        false,
        false,
    ));
    let hero_badge = make_label("確認中…", "mm-badge", false, false, false);
    hero_badge.set_valign(gtk::Align::Center);
    hero_title_row.append(&hero_badge);
    hero_mid.append(&hero_title_row);

    let hero_subtitle = make_label(
        "ステップ 1 → 2 → 3 の順にボタンを押すと、記憶の自動バックアップを始められます。",
        "mm-muted",
        true,
        false,
        false,
    );
    hero_mid.append(&hero_subtitle);
    hero_top.append(&hero_mid);

    let hero_actions = make_box(false, 6, "");
    hero_actions.set_valign(gtk::Align::Center);
    let hero_open_web_btn = gtk::Button::with_label("GitHub で開く");
    hero_open_web_btn.add_css_class("mm-action");
    hero_open_web_btn.set_tooltip_text(Some("連携先のリポジトリをブラウザで開きます"));
    let hero_sync_btn = gtk::Button::with_label("今すぐバックアップ");
    hero_sync_btn.add_css_class("mm-primary");
    hero_sync_btn.set_tooltip_text(Some("現在の記憶を今すぐ GitHub へ同期します (Ctrl+Shift+B)"));
    hero_actions.append(&hero_open_web_btn);
    hero_actions.append(&hero_sync_btn);
    hero_top.append(&hero_actions);
    hero.append(&hero_top);

    let stepper = make_box(false, 8, "mm-gh-stepper");
    let pill_step1 = make_label("① ログイン", "mm-gh-step-pill", false, false, false);
    let sep1 = make_label("›", "mm-muted", false, false, false);
    let pill_step2 = make_label("② リポジトリ", "mm-gh-step-pill", false, false, false);
    let sep2 = make_label("›", "mm-muted", false, false, false);
    let pill_step3 = make_label("③ バックアップ開始", "mm-gh-step-pill", false, false, false);
    stepper.append(&pill_step1);
    stepper.append(&sep1);
    stepper.append(&pill_step2);
    stepper.append(&sep2);
    stepper.append(&pill_step3);
    hero.append(&stepper);
    page.append(&hero);

    // ---- 2. Intro Guide Callout ----
    let intro_box = make_box(true, 4, "mm-gh-guide-box");
    intro_box.append(&make_label(
        "はじめての連携ガイド",
        "mm-settings-row-title",
        false,
        false,
        false,
    ));
    intro_box.append(&make_label(
        "共有ノートや各 AI ツールの Markdown 記憶を更新するたびに、非公開 (Private) の GitHub リポジトリへ自動で控えを残します。下のステップ 1・2・3 を上から順に押すだけで完了し、トークンやパスワードをアプリ設定に保存することはありません。",
        "mm-muted",
        true,
        false,
        false,
    ));
    page.append(&intro_box);

    // ---- 3. Step 1 Card ----
    let step1_card = make_box(true, 0, "mm-settings-group mm-gh-step-card");
    let (s1_hdr, step1_num, step1_badge) =
        make_step_header("1", "ステップ 1 · GitHub アカウントを接続する", "確認中…");
    step1_card.append(&s1_hdr);

    let s1_body = make_box(true, 10, "mm-settings-row");
    s1_body.append(&make_label(
        "この PC の GitHub CLI (gh) と Git を使って認証します。まだログインしていない場合は「GitHub にログイン…」を押すと専用端末が開き、ブラウザ認証とワンタイムコードの自動コピーが行われます（パスワードやトークンはこのアプリに保存しません）。",
        "mm-muted",
        true,
        false,
        false,
    ));

    let env_grp = make_box(true, 0, "mm-settings-group");
    let r_git = make_box(false, 10, "mm-settings-row");
    r_git.append(&make_label("Git コマンド", "mm-settings-row-title", false, false, false));
    let env_git_label = make_label("確認中…", "mm-muted mm-mono", false, true, true);
    env_git_label.set_hexpand(true);
    env_git_label.set_xalign(1.0);
    r_git.append(&env_git_label);
    env_grp.append(&r_git);

    let r_gh = make_box(false, 10, "mm-settings-row");
    r_gh.append(&make_label("GitHub アカウント", "mm-settings-row-title", false, false, false));
    let env_gh_label = make_label("確認中…", "mm-muted mm-mono", false, true, true);
    env_gh_label.set_hexpand(true);
    env_gh_label.set_xalign(1.0);
    r_gh.append(&env_gh_label);
    env_grp.append(&r_gh);

    let r_watch = make_box(false, 10, "mm-settings-row");
    r_watch.append(&make_label("バックグラウンド監視", "mm-settings-row-title", false, false, false));
    let env_watcher_label = make_label("確認中…", "mm-muted mm-mono", false, true, true);
    env_watcher_label.set_hexpand(true);
    env_watcher_label.set_xalign(1.0);
    r_watch.append(&env_watcher_label);
    env_grp.append(&r_watch);
    s1_body.append(&env_grp);

    let s1_btns = make_box(false, 8, "");
    let login_btn = gtk::Button::with_label("GitHub にログイン…");
    login_btn.add_css_class("mm-action");
    let refresh_env_btn = gtk::Button::with_label("接続状態を再確認");
    refresh_env_btn.add_css_class("mm-action");
    s1_btns.append(&login_btn);
    s1_btns.append(&refresh_env_btn);
    s1_body.append(&s1_btns);
    step1_card.append(&s1_body);
    page.append(&step1_card);

    // ---- 4. Step 2 Card ----
    let step2_card = make_box(true, 0, "mm-settings-group mm-gh-step-card");
    let (s2_hdr, step2_num, step2_badge) =
        make_step_header("2", "ステップ 2 · バックアップ先リポジトリを選ぶ（Private 推奨）", "未設定");
    step2_card.append(&s2_hdr);

    let s2_body = make_box(true, 10, "mm-settings-row");
    s2_body.append(&make_label(
        "AI の記憶には作業中のメモやコード片が含まれるため、非公開 (Private) リポジトリの使用を強くおすすめします。「専用 Private リポジトリを作成して連携…」を押すと作成から初回同期までまとめて完了します。",
        "mm-muted",
        true,
        false,
        false,
    ));

    let s2_pick_btns = make_box(false, 8, "");
    let create_private_btn = gtk::Button::with_label("専用 Private リポジトリを作成して連携…");
    create_private_btn.add_css_class("mm-action");
    let pick_repo_btn = gtk::Button::with_label("既存の自分のリポジトリから選ぶ…");
    pick_repo_btn.add_css_class("mm-action");
    s2_pick_btns.append(&create_private_btn);
    s2_pick_btns.append(&pick_repo_btn);
    s2_body.append(&s2_pick_btns);

    let s2_form = make_box(true, 0, "mm-settings-group");
    let s2_repo_row = make_box(false, 8, "mm-settings-row");
    let s2_repo_lbl = make_label("リポジトリ", "mm-settings-row-title", false, false, false);
    s2_repo_lbl.set_size_request(88, -1);
    s2_repo_lbl.set_valign(gtk::Align::Center);
    s2_repo_row.append(&s2_repo_lbl);
    let repo_entry = make_form_entry("owner/agent-memory-backup または Git URL");
    s2_repo_row.append(&repo_entry);
    let open_web_btn = gtk::Button::with_label("GitHub で開く");
    open_web_btn.add_css_class("mm-action");
    open_web_btn.set_valign(gtk::Align::Center);
    s2_repo_row.append(&open_web_btn);
    s2_form.append(&s2_repo_row);

    let s2_br_row = make_box(false, 8, "mm-settings-row");
    let s2_br_lbl = make_label("ブランチ", "mm-settings-row-title", false, false, false);
    s2_br_lbl.set_size_request(88, -1);
    s2_br_lbl.set_valign(gtk::Align::Center);
    s2_br_row.append(&s2_br_lbl);
    let branch_entry = make_form_entry("main");
    branch_entry.set_hexpand(false);
    branch_entry.set_width_chars(18);
    s2_br_row.append(&branch_entry);
    s2_br_row.append(&make_label(
        "既定は main です。既存リポジトリに合わせる場合のみ変更してください。",
        "mm-muted",
        true,
        false,
        false,
    ));
    s2_form.append(&s2_br_row);
    s2_body.append(&s2_form);

    let public_warn_box = make_box(false, 8, "mm-gh-warning-banner");
    public_warn_box.set_visible(false);
    let warn_icon = gtk::Image::from_icon_name("dialog-warning-symbolic");
    warn_icon.set_valign(gtk::Align::Center);
    public_warn_box.append(&warn_icon);
    public_warn_box.append(&make_label(
        "注意: 指定されたリポジトリは公開 (Public) です。共有記憶が第三者に閲覧される恐れがあるため、上の「専用 Private リポジトリを作成して連携…」で非公開リポジトリへ切り替えることを推奨します。",
        "mm-muted",
        true,
        false,
        false,
    ));
    s2_body.append(&public_warn_box);

    step2_card.append(&s2_body);
    page.append(&step2_card);

    // ---- 5. Step 3 Card ----
    let step3_card = make_box(true, 0, "mm-settings-group mm-gh-step-card");
    let (s3_hdr, step3_num, step3_badge) =
        make_step_header("3", "ステップ 3 · バックアップ範囲と自動同期を設定して開始する", "待機中");
    step3_card.append(&s3_hdr);

    let s3_grp = make_box(true, 0, "");
    let s3_en_row = make_box(false, 12, "mm-settings-row");
    let s3_en_left = make_box(true, 2, "");
    s3_en_left.set_hexpand(true);
    s3_en_left.set_valign(gtk::Align::Center);
    s3_en_left.append(&make_label(
        "GitHub バックアップを有効にする",
        "mm-settings-row-title",
        false,
        false,
        false,
    ));
    s3_en_left.append(&make_label(
        "オンにすると、専用キャッシュに控えを作り指定リポジトリへプッシュします",
        "mm-muted",
        true,
        false,
        false,
    ));
    s3_en_row.append(&s3_en_left);
    let enabled_switch = gtk::Switch::builder()
        .active(false)
        .valign(gtk::Align::Center)
        .build();
    s3_en_row.append(&enabled_switch);
    s3_grp.append(&s3_en_row);

    let s3_auto_row = make_box(false, 12, "mm-settings-row");
    let s3_auto_left = make_box(true, 2, "");
    s3_auto_left.set_hexpand(true);
    s3_auto_left.set_valign(gtk::Align::Center);
    s3_auto_left.append(&make_label(
        "記憶を更新するたびに自動バックアップ",
        "mm-settings-row-title",
        false,
        false,
        false,
    ));
    s3_auto_left.append(&make_label(
        "MCP・CLI・GUI の保存に加え、各ツールが直接 Markdown を更新したときも 3 秒後に自動同期します",
        "mm-muted",
        true,
        false,
        false,
    ));
    s3_auto_row.append(&s3_auto_left);
    let auto_switch = gtk::Switch::builder()
        .active(true)
        .valign(gtk::Align::Center)
        .build();
    s3_auto_row.append(&auto_switch);
    s3_grp.append(&s3_auto_row);

    let s3_scope_row = make_box(true, 8, "mm-settings-row");
    s3_scope_row.append(&make_label(
        "バックアップ対象（必要なものだけ選択）",
        "mm-settings-row-title",
        false,
        false,
        false,
    ));
    s3_scope_row.append(&make_label(
        "共有記憶 (~/.local/share/agent-memory/)",
        "mm-gh-scope-group-label",
        false,
        false,
        false,
    ));
    let scope_row_1 = make_box(false, 14, "");
    let chk_shared_notes = gtk::CheckButton::with_label("共有ノート (notes/)");
    chk_shared_notes.set_active(true);
    let chk_history = gtk::CheckButton::with_label("変更履歴 (history/)");
    chk_history.set_active(true);
    let chk_trash = gtk::CheckButton::with_label("ゴミ箱 (trash/)");
    chk_trash.set_active(true);
    let chk_config = gtk::CheckButton::with_label("除外設定 (config.json)");
    chk_config.set_active(true);
    scope_row_1.append(&chk_shared_notes);
    scope_row_1.append(&chk_history);
    scope_row_1.append(&chk_trash);
    scope_row_1.append(&chk_config);
    s3_scope_row.append(&scope_row_1);

    s3_scope_row.append(&make_label(
        "各 AI ツールの編集可能な Markdown 記憶",
        "mm-gh-scope-group-label",
        false,
        false,
        false,
    ));
    let scope_row_2 = make_box(false, 14, "");
    let chk_claude = gtk::CheckButton::with_label("Claude Code MD");
    chk_claude.set_active(true);
    let chk_codex = gtk::CheckButton::with_label("Codex MD");
    chk_codex.set_active(true);
    let chk_antigravity = gtk::CheckButton::with_label("Antigravity MD");
    chk_antigravity.set_active(true);
    scope_row_2.append(&chk_claude);
    scope_row_2.append(&chk_codex);
    scope_row_2.append(&chk_antigravity);
    s3_scope_row.append(&scope_row_2);

    s3_scope_row.append(&make_label(
        "※ index.sqlite・recall.log・backups/・OpenCode DB・会話 JSONL/動画・github-backup.json（この設定ファイル）は安全のため対象外です。",
        "mm-muted",
        true,
        false,
        false,
    ));
    s3_grp.append(&s3_scope_row);

    let s3_pol_row = make_box(false, 10, "mm-settings-row");
    let s3_pol_left = make_box(true, 2, "");
    s3_pol_left.set_hexpand(true);
    s3_pol_left.set_valign(gtk::Align::Center);
    s3_pol_left.append(&make_label(
        "秘密情報が見つかったときの動作",
        "mm-settings-row-title",
        false,
        false,
        false,
    ));
    s3_pol_left.append(&make_label(
        "共有記憶は秘密情報があると常に同期を中断します。ツール記憶は既定で送信側のみ伏せ字にします（ローカル原本は不変更）",
        "mm-muted",
        true,
        false,
        false,
    ));
    s3_pol_row.append(&s3_pol_left);
    let secret_policy_dd = gtk::DropDown::from_strings(&[
        "伏せ字にして続行 (推奨)",
        "検出時は中断",
    ]);
    secret_policy_dd.add_css_class("mm-filter-dd");
    secret_policy_dd.set_valign(gtk::Align::Center);
    s3_pol_row.append(&secret_policy_dd);
    s3_grp.append(&s3_pol_row);

    let s3_cta_row = make_box(false, 8, "mm-settings-row");
    s3_cta_row.append(&make_label(
        "リポジトリを保存して初回の同期を行います。",
        "mm-muted",
        true,
        false,
        false,
    ));
    let s3_spacer = make_box(false, 0, "");
    s3_spacer.set_hexpand(true);
    s3_cta_row.append(&s3_spacer);
    let save_only_btn = gtk::Button::with_label("設定のみ保存");
    save_only_btn.add_css_class("mm-action");
    let save_and_sync_btn = gtk::Button::with_label("設定を保存して今すぐバックアップ");
    save_and_sync_btn.add_css_class("mm-primary");
    s3_cta_row.append(&save_only_btn);
    s3_cta_row.append(&save_and_sync_btn);
    s3_grp.append(&s3_cta_row);

    step3_card.append(&s3_grp);
    page.append(&step3_card);

    // ---- 6. Section 4: 同期状況・復元・詳細管理 ----
    let sec4 = make_box(true, 10, "");
    sec4.append(&make_settings_section_header("同期状況・復元・詳細管理"));

    let tiles = make_box(false, 10, "");
    tiles.set_homogeneous(true);
    let (t1, metric_files_val, metric_files_sub) = make_metric_tile("対象ファイル");
    let (t2, metric_pending_val, metric_pending_sub) = make_metric_tile("未送信キュー");
    let (t3, metric_last_val, metric_last_sub) = make_metric_tile("最終バックアップ");
    let (t4, metric_watch_val, metric_watch_sub) = make_metric_tile("監視デーモン");
    tiles.append(&t1);
    tiles.append(&t2);
    tiles.append(&t3);
    tiles.append(&t4);
    sec4.append(&tiles);

    let mgmt_grp = make_box(true, 0, "mm-settings-group");

    let row_sync = make_box(false, 12, "mm-settings-row");
    let row_sync_left = make_box(true, 2, "");
    row_sync_left.set_hexpand(true);
    row_sync_left.set_valign(gtk::Align::Center);
    row_sync_left.append(&make_label(
        "今すぐ手動バックアップ (Ctrl+Shift+B)",
        "mm-settings-row-title",
        false,
        false,
        false,
    ));
    row_sync_left.append(&make_label(
        "差分がある場合のみ新しいコミットを作成して GitHub へプッシュします",
        "mm-muted",
        true,
        false,
        false,
    ));
    row_sync.append(&row_sync_left);
    let sync_now_btn = gtk::Button::with_label("今すぐバックアップ");
    sync_now_btn.add_css_class("mm-primary");
    sync_now_btn.set_valign(gtk::Align::Center);
    row_sync.append(&sync_now_btn);
    mgmt_grp.append(&row_sync);

    let row_restore = make_box(false, 12, "mm-settings-row");
    let row_restore_left = make_box(true, 2, "");
    row_restore_left.set_hexpand(true);
    row_restore_left.set_valign(gtk::Align::Center);
    row_restore_left.append(&make_label(
        "GitHub バックアップから別の PC へ復元",
        "mm-settings-row-title",
        false,
        false,
        false,
    ));
    row_restore_left.append(&make_label(
        "事前に追加・競合件数を確認したあと、スキップ / 上書き（退避あり）/ 別名復元を選んで取り込めます",
        "mm-muted",
        true,
        false,
        false,
    ));
    row_restore.append(&row_restore_left);
    let restore_btn = gtk::Button::with_label("復元ウィザードを開く…");
    restore_btn.add_css_class("mm-action");
    restore_btn.set_valign(gtk::Align::Center);
    row_restore.append(&restore_btn);
    mgmt_grp.append(&row_restore);

    let row_log = make_box(false, 12, "mm-settings-row");
    let row_log_left = make_box(true, 2, "");
    row_log_left.set_hexpand(true);
    row_log_left.set_valign(gtk::Align::Center);
    row_log_left.append(&make_label(
        "同期履歴・エラーログを確認",
        "mm-settings-row-title",
        false,
        false,
        false,
    ));
    let log_sub_label = make_label(
        "直近のバックアップ結果やエラー詳細を確認します",
        "mm-muted",
        true,
        false,
        false,
    );
    row_log_left.append(&log_sub_label);
    row_log.append(&row_log_left);
    let log_btn = gtk::Button::with_label("ログを表示…");
    log_btn.add_css_class("mm-action");
    log_btn.set_valign(gtk::Align::Center);
    row_log.append(&log_btn);
    mgmt_grp.append(&row_log);

    let row_unlink = make_box(false, 12, "mm-settings-row");
    let row_unlink_left = make_box(true, 2, "");
    row_unlink_left.set_hexpand(true);
    row_unlink_left.set_valign(gtk::Align::Center);
    row_unlink_left.append(&make_label(
        "GitHub 連携を解除",
        "mm-settings-row-title",
        false,
        false,
        false,
    ));
    row_unlink_left.append(&make_label(
        "この PC の設定 (github-backup.json) だけを削除します。ローカルの記憶ファイルと GitHub 上のリポジトリはそのまま残ります",
        "mm-muted",
        true,
        false,
        false,
    ));
    row_unlink.append(&row_unlink_left);
    let unlink_btn = gtk::Button::with_label("連携を解除…");
    unlink_btn.add_css_class("mm-danger");
    unlink_btn.set_valign(gtk::Align::Center);
    row_unlink.append(&unlink_btn);
    mgmt_grp.append(&row_unlink);

    sec4.append(&mgmt_grp);
    let initial_paths = store.paths();
    let paths_caption_label = make_label(
        &format!(
            "設定ファイル: {}  ·  ミラー作業領域: {}",
            initial_paths.github_config().display(),
            initial_paths.github_mirror_dir().display(),
        ),
        "mm-settings-caption mm-mono",
        true,
        true,
        false,
    );
    sec4.append(&paths_caption_label);
    page.append(&sec4);

    (
        sc.upcast(),
        GitHubPageWidgets {
            hero_badge,
            hero_subtitle,
            hero_sync_btn,
            hero_open_web_btn,
            pill_step1,
            pill_step2,
            pill_step3,
            intro_box,
            step1_card,
            step1_num,
            step1_badge,
            env_git_label,
            env_gh_label,
            env_watcher_label,
            login_btn,
            refresh_env_btn,
            step2_card,
            step2_num,
            step2_badge,
            create_private_btn,
            pick_repo_btn,
            repo_entry,
            open_web_btn,
            branch_entry,
            public_warn_box,
            step3_card,
            step3_num,
            step3_badge,
            enabled_switch,
            auto_switch,
            chk_shared_notes,
            chk_history,
            chk_trash,
            chk_config,
            chk_claude,
            chk_codex,
            chk_antigravity,
            secret_policy_dd,
            save_and_sync_btn,
            save_only_btn,
            metric_files_val,
            metric_files_sub,
            metric_pending_val,
            metric_pending_sub,
            metric_last_val,
            metric_last_sub,
            metric_watch_val,
            metric_watch_sub,
            sync_now_btn,
            restore_btn,
            log_btn,
            log_sub_label,
            unlink_btn,
            paths_caption_label,
            debounce_secs: Cell::new(3),
            busy: Cell::new(false),
            env_loaded: Cell::new(false),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn authed_env(is_private: Option<bool>) -> GitHubEnvInfo {
        GitHubEnvInfo {
            git_available: true,
            git_version: "git version 2.50.0".into(),
            gh_available: true,
            gh_authenticated: true,
            gh_user: "octocat".into(),
            gh_protocol: "ssh".into(),
            repo_resolved_url: "git@github.com:octocat/agent-memory-backup.git".into(),
            repo_is_private: is_private,
            repo_web_url: is_private.map(|_| "https://github.com/octocat/agent-memory-backup".into()),
            warning: None,
        }
    }

    #[test]
    fn guide_summary_starts_at_step1_when_unauthenticated() {
        let env = GitHubEnvInfo {
            git_available: true,
            gh_available: true,
            gh_authenticated: false,
            ..Default::default()
        };
        let sum = compute_guide_summary(
            false,
            &GitHubBackupConfig::default(),
            None,
            &GitHubSyncStatus::default(),
            Some(&env),
        );
        assert_eq!(sum.step1_state, StepState::Current);
        assert_eq!(sum.step2_state, StepState::Pending);
        assert_eq!(sum.step3_state, StepState::Pending);
        assert!(!sum.all_done);
        assert!(!sum.can_sync);
    }

    #[test]
    fn guide_summary_advances_to_step2_when_logged_in_without_repo() {
        let env = GitHubEnvInfo {
            git_available: true,
            gh_available: true,
            gh_authenticated: true,
            gh_user: "octocat".into(),
            ..Default::default()
        };
        let sum = compute_guide_summary(
            false,
            &GitHubBackupConfig::default(),
            None,
            &GitHubSyncStatus::default(),
            Some(&env),
        );
        assert_eq!(sum.step1_state, StepState::Done);
        assert_eq!(sum.step1_badge, "認証済み (@octocat)");
        assert_eq!(sum.step2_state, StepState::Current);
        assert_eq!(sum.step3_state, StepState::Pending);
        assert!(!sum.all_done);
    }

    #[test]
    fn guide_summary_warns_on_public_repo_and_handles_all_done() {
        let cfg = GitHubBackupConfig {
            enabled: true,
            repo: "octocat/agent-memory-backup".into(),
            branch: "main".into(),
            ..Default::default()
        };
        let st = GitHubSyncStatus {
            last_status: "ok".into(),
            last_commit: "abcdef123456".into(),
            last_success_at: "2026-12-29T09:00:00Z".into(),
            total_files: 120,
            ..Default::default()
        };

        let warn_sum = compute_guide_summary(true, &cfg, None, &st, Some(&authed_env(Some(false))));
        assert!(warn_sum.public_repo_warning);
        assert_eq!(warn_sum.step2_state, StepState::Warn);
        assert!(!warn_sum.all_done);

        let ok_sum = compute_guide_summary(true, &cfg, None, &st, Some(&authed_env(Some(true))));
        assert!(!ok_sum.public_repo_warning);
        assert_eq!(ok_sum.step1_state, StepState::Done);
        assert_eq!(ok_sum.step2_state, StepState::Done);
        assert_eq!(ok_sum.step3_state, StepState::Done);
        assert!(ok_sum.all_done);
        assert!(ok_sum.can_sync);
        assert_eq!(
            ok_sum.web_url.as_deref(),
            Some("https://github.com/octocat/agent-memory-backup")
        );
    }

    #[test]
    fn guide_summary_reports_error_paused_and_config_error() {
        let mut cfg = GitHubBackupConfig {
            enabled: false,
            repo: "octocat/agent-memory-backup".into(),
            ..Default::default()
        };
        let paused = compute_guide_summary(
            true,
            &cfg,
            None,
            &GitHubSyncStatus::default(),
            Some(&authed_env(Some(true))),
        );
        assert_eq!(paused.overall_badge_text, "一時停止中");
        assert_eq!(paused.step3_state, StepState::Warn);

        cfg.enabled = true;
        let err_st = GitHubSyncStatus {
            last_status: "error".into(),
            last_error: "network timeout".into(),
            ..Default::default()
        };
        let sync_err = compute_guide_summary(
            true,
            &cfg,
            None,
            &err_st,
            Some(&authed_env(Some(true))),
        );
        assert_eq!(sync_err.overall_badge_text, "同期エラー");
        assert_eq!(sync_err.overall_badge_class, "project");
        assert_eq!(sync_err.step3_state, StepState::Warn);

        let cfg_err = compute_guide_summary(
            true,
            &cfg,
            Some("JSON parse error"),
            &GitHubSyncStatus::default(),
            None,
        );
        assert_eq!(cfg_err.overall_badge_text, "設定エラー");
        assert!(!cfg_err.can_sync);
    }

    #[test]
    fn format_sync_time_and_watcher_labels_work() {
        assert_eq!(format_sync_time_local(""), "未実行");
        assert_eq!(format_sync_time_local("not-a-date"), "not-a-date");
        let formatted = format_sync_time_local("2026-12-29T00:00:00Z");
        assert!(formatted.contains("-12-2") || formatted.contains("2026-12-29"));
        assert_eq!(watcher_state_labels(WatcherServiceState::Active).0, "稼働中");
        assert_eq!(
            watcher_state_labels(WatcherServiceState::NotInstalled).0,
            "未反映"
        );
    }
}
