//! `agent-memory-manager` の GTK4 / libadwaita ウィンドウ実装 (macOS Tahoe / Liquid Glass)。

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::time::Duration;

use adw::prelude::*;
use app_common::{
    clear_box, clear_listbox, get_textview_text, make_box, make_label, make_text_editor, rsvg,
    set_textview_text, show_error_dialog, validate_css,
};
use common_glass as glass;

use crate::adapters::SOURCE_ORDER;
use crate::agent_import::{
    AgentImportCandidate, AgentImportOptions, AgentImportScan, CandidateConflictStatus,
    ImportSecretPolicy,
};
use crate::github::{
    GitHubBackupConfig, GitHubEnvInfo, GitHubRepoItem, RestoreOptions, ToolSecretPolicy,
    WatcherServiceState,
};
use crate::github_page::{
    apply_step_visuals, build_github_page, compute_guide_summary, copy_text_to_clipboard,
    format_sync_time_local, launch_gh_login_terminal, open_github_url, set_button_emphasis,
    watcher_state_labels, GitHubPageWidgets, StepState,
};
use crate::graph_view::{build_graph_page, GraphWidgets};
use crate::index::Hit;
use crate::notes::TYPES as NOTE_TYPES;
use crate::storage::{CustomSourceFormat, StorageMigrationMode};
use crate::storage_page::{build_storage_page, StoragePageWidgets};
use crate::store::{
    format_bytes, format_timestamp, kind_label, source_label, AgyMdItem, BackupItem,
    ClaudeFileItem, CodexFileItem, DocDetail, HistoryItem, MemoryStore, OverviewStats,
    SharedNoteItem, TrashItem,
};
use crate::transfer::{ConflictPolicy, ExportOptions, ImportOptions};

pub const APP_ID: &str = "io.github.hatake716.AgentMemoryManager";
pub const STYLE_CSS: &str = include_str!("style.css");
pub const ICON_SVG: &[u8] = include_bytes!("icon.svg");

pub const GLASS_SIDEBAR_SELECTORS: &[&str] = &[
    "window.memory-manager overlay-split-view.mm-split:not(.collapsed) > .sidebar-pane",
];
const GLASS_SIDEBAR_LIGHT_RGB: (u8, u8, u8) = (242, 242, 246);
const GLASS_SIDEBAR_DARK_RGB: (u8, u8, u8) = (41, 43, 50);

const SECTIONS: &[(&str, &[(&str, &str, &str)])] = &[
    (
        "共有記憶",
        &[
            ("search", "system-search-symbolic", "横断検索"),
            ("graph", "network-workgroup-symbolic", "グラフビュー"),
            ("shared", "document-edit-symbolic", "共有ノート"),
            ("history", "document-open-recent-symbolic", "変更履歴"),
            ("trash", "user-trash-symbolic", "ゴミ箱"),
        ],
    ),
    (
        "エージェント",
        &[
            ("claude", "folder-documents-symbolic", "Claude Code"),
            ("codex", "accessories-text-editor-symbolic", "Codex"),
            ("opencode", "utilities-terminal-symbolic", "OpenCode"),
            ("antigravity", "starred-symbolic", "Antigravity"),
        ],
    ),
    (
        "システム",
        &[
            ("github", "emblem-synchronizing-symbolic", "GitHub 連携"),
            ("storage", "folder-symbolic", "保存先・読み込み"),
            ("config", "preferences-system-symbolic", "除外設定・バックアップ"),
            ("index", "drive-harddisk-symbolic", "索引・自動想起ログ"),
        ],
    ),
];

fn page_meta(page_id: &str) -> (&'static str, &'static str) {
    match page_id {
        "search" => ("横断検索", "4 つの AI と共有ノート・外部記憶を検索"),
        "graph" => ("グラフビュー", "記憶のつながりをインタラクティブに探索"),
        "shared" => ("共有ノート", "notes/*.md — 上書き時は history/ に自動退避"),
        "history" => ("変更履歴", "history/ — 過去版の差分確認・復元"),
        "trash" => ("ゴミ箱", "trash/ — 取り消した共有ノートの確認・復元"),
        "claude" => ("Claude Code", "~/.claude/projects/*/memory/*.md"),
        "codex" => ("Codex", "memories_v2 / memories / state_*.sqlite"),
        "opencode" => ("OpenCode", "opencode.db（閲覧専用）"),
        "antigravity" => ("Antigravity", "conversation_summaries.db / brain / knowledge"),
        "github" => ("GitHub 連携", "手順に沿ってボタン操作だけで記憶を自動バックアップ"),
        "storage" => (
            "保存先・読み込み",
            "保存ディレクトリの変更・AI 記憶の一括取込・外部フォルダ登録",
        ),
        "config" => ("除外設定・バックアップ", "config.json・エクスポート/インポート・backups/"),
        "index" => ("索引・自動想起ログ", "index.sqlite・接続診断・recall.log"),
        _ => ("AI 共有記憶", "Claude Code・Codex・OpenCode・Antigravity"),
    }
}

pub fn install_style(display: Option<&gtk::gdk::Display>) -> Vec<String> {
    let provider = gtk::CssProvider::new();
    let errors: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let errs_clone = errors.clone();
    provider.connect_parsing_error(move |_, _, err| {
        errs_clone.borrow_mut().push(err.message().to_string());
    });
    provider.load_from_string(STYLE_CSS);

    if let Some(disp) = display.cloned().or_else(gtk::gdk::Display::default) {
        glass::bind_color_scheme(&disp, &provider);
        gtk::style_context_add_provider_for_display(
            &disp,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_USER + 1,
        );
        if let Some(glass_style) = glass::install(
            &disp,
            glass::find_settings("agent-memory-manager"),
            GLASS_SIDEBAR_SELECTORS,
            GLASS_SIDEBAR_LIGHT_RGB,
            GLASS_SIDEBAR_DARK_RGB,
            gtk::STYLE_PROVIDER_PRIORITY_USER + 2,
        ) {
            std::mem::forget(glass_style);
        }
    }

    // アプリケーション生存期間中は CssProvider を保持する
    std::mem::forget(provider);

    let out = errors.borrow().clone();
    out
}

pub fn check_self_check() -> Result<(), String> {
    let handle = rsvg::Handle::from_data(ICON_SVG).map_err(|e| format!("icon.svg error: {e}"))?;
    let _ = handle.intrinsic_size_in_pixels();

    if let Err(errs) = validate_css(STYLE_CSS) {
        return Err(format!("CSS error (style.css): {errs:?}"));
    }
    for tint in [0.0, 0.6, 1.0] {
        let css = glass::css(
            GLASS_SIDEBAR_SELECTORS,
            GLASS_SIDEBAR_LIGHT_RGB,
            GLASS_SIDEBAR_DARK_RGB,
            tint,
        );
        if let Err(errs) = validate_css(&css) {
            return Err(format!("CSS error (glass tint={tint}): {errs:?}"));
        }
    }
    let errs = install_style(gtk::gdk::Display::default().as_ref());
    if !errs.is_empty() {
        return Err(format!("Style provider errors: {errs:?}"));
    }
    Ok(())
}

// ---- Widget Groups ----

struct SearchWidgets {
    entry: gtk::SearchEntry,
    source_dd: gtk::DropDown,
    kind_dd: gtk::DropDown,
    listbox: gtk::ListBox,
    detail_title: gtk::Label,
    detail_meta: gtk::Label,
    detail_path: gtk::Label,
    detail_tv: gtk::TextView,
    open_shared_btn: gtk::Button,
    save_md_btn: gtk::Button,
    full_session_btn: gtk::Button,
    graph_btn: gtk::Button,
    correct_btn: gtk::Button,
    row_ids: RefCell<Vec<String>>,
    current_doc: RefCell<Option<DocDetail>>,
}

struct SharedWidgets {
    filter_entry: gtk::SearchEntry,
    import_btn: gtk::Button,
    new_btn: gtk::Button,
    save_btn: gtk::Button,
    listbox: gtk::ListBox,
    raw_toggle: gtk::ToggleButton,
    inspector: gtk::Box,
    name_entry: gtk::Entry,
    desc_entry: gtk::Entry,
    type_dd: gtk::DropDown,
    project_entry: gtk::Entry,
    agent_entry: gtk::Entry,
    corrects_entry: gtk::Entry,
    body_tv: gtk::TextView,
    meta_label: gtk::Label,
    graph_btn: gtk::Button,
    forget_btn: gtk::Button,
    view_hist_btn: gtk::Button,
    items: RefCell<Vec<SharedNoteItem>>,
    selected_stem: RefCell<Option<String>>,
}

struct HistoryWidgets {
    filter_entry: gtk::SearchEntry,
    listbox: gtk::ListBox,
    detail_title: gtk::Label,
    detail_meta: gtk::Label,
    diff_toggle: gtk::ToggleButton,
    restore_btn: gtk::Button,
    delete_btn: gtk::Button,
    tv: gtk::TextView,
    items: RefCell<Vec<HistoryItem>>,
    selected: RefCell<Option<HistoryItem>>,
}

struct TrashWidgets {
    filter_entry: gtk::SearchEntry,
    listbox: gtk::ListBox,
    detail_title: gtk::Label,
    detail_meta: gtk::Label,
    restore_btn: gtk::Button,
    delete_btn: gtk::Button,
    tv: gtk::TextView,
    items: RefCell<Vec<TrashItem>>,
    selected: RefCell<Option<TrashItem>>,
}

struct ClaudeWidgets {
    project_dd: gtk::DropDown,
    search_entry: gtk::SearchEntry,
    new_btn: gtk::Button,
    listbox: gtk::ListBox,
    detail_title: gtk::Label,
    detail_path: gtk::Label,
    save_btn: gtk::Button,
    copy_btn: gtk::Button,
    delete_btn: gtk::Button,
    tv: gtk::TextView,
    items: RefCell<Vec<ClaudeFileItem>>,
    selected: RefCell<Option<ClaudeFileItem>>,
    project_slugs: RefCell<Vec<String>>,
    reloading_dd: Cell<bool>,
}

enum CodexRow {
    Thread(Hit),
    File(CodexFileItem),
}

struct CodexWidgets {
    mode_dd: gtk::DropDown,
    search_entry: gtk::SearchEntry,
    new_btn: gtk::Button,
    listbox: gtk::ListBox,
    detail_title: gtk::Label,
    detail_path: gtk::Label,
    save_btn: gtk::Button,
    copy_btn: gtk::Button,
    tv: gtk::TextView,
    rows: RefCell<Vec<CodexRow>>,
    selected: RefCell<Option<CodexRow>>,
}

struct OpenCodeWidgets {
    search_entry: gtk::SearchEntry,
    listbox: gtk::ListBox,
    detail_title: gtk::Label,
    detail_meta: gtk::Label,
    full_toggle: gtk::ToggleButton,
    copy_btn: gtk::Button,
    tv: gtk::TextView,
    hits: RefCell<Vec<Hit>>,
    selected: RefCell<Option<Hit>>,
}

enum AgyRow {
    Session(Hit),
    Md(AgyMdItem),
}

struct AgyWidgets {
    mode_dd: gtk::DropDown,
    search_entry: gtk::SearchEntry,
    listbox: gtk::ListBox,
    detail_title: gtk::Label,
    detail_meta: gtk::Label,
    save_btn: gtk::Button,
    full_toggle: gtk::ToggleButton,
    copy_btn: gtk::Button,
    tv: gtk::TextView,
    rows: RefCell<Vec<AgyRow>>,
    selected: RefCell<Option<AgyRow>>,
}

struct ConfigWidgets {
    status_label: gtk::Label,
    save_btn: gtk::Button,
    reset_btn: gtk::Button,
    source_switches: Vec<(&'static str, gtk::Switch)>,
    projects_tv: gtk::TextView,
    gh_link_badge: gtk::Label,
    gh_link_summary: gtk::Label,
    gh_open_page_btn: gtk::Button,
    storage_link_badge: gtk::Label,
    storage_link_summary: gtk::Label,
    storage_open_page_btn: gtk::Button,
    export_summary_label: gtk::Label,
    export_btn: gtk::Button,
    import_btn: gtk::Button,
    backups_path_label: gtk::Label,
    backup_listbox: gtk::ListBox,
    backup_title: gtk::Label,
    backup_meta: gtk::Label,
    backup_diff_toggle: gtk::ToggleButton,
    backup_restore_btn: gtk::Button,
    backup_tv: gtk::TextView,
    backups: RefCell<Vec<BackupItem>>,
    selected_backup: RefCell<Option<BackupItem>>,
}

struct IndexWidgets {
    metric_total: gtk::Label,
    metric_size: gtk::Label,
    metric_notes: gtk::Label,
    metric_hist_trash: gtk::Label,
    metric_recall: gtk::Label,
    metric_recall_sub: gtk::Label,
    metric_updated: gtk::Label,
    btn_refresh: gtk::Button,
    btn_force: gtk::Button,
    btn_recreate: gtk::Button,
    hooks_btn: gtk::Button,
    nohooks_btn: gtk::Button,
    clear_rec_btn: gtk::Button,
    doctor_box: gtk::Box,
    recall_only_injected: gtk::CheckButton,
    recall_listbox: gtk::ListBox,
}

struct AppState {
    store: MemoryStore,
    window: adw::ApplicationWindow,
    toast_overlay: adw::ToastOverlay,
    split: adw::OverlaySplitView,
    stack: gtk::Stack,
    sidebar_list: gtk::ListBox,
    nav_rows: HashMap<&'static str, gtk::ListBoxRow>,
    nav_row_order: Vec<&'static str>,
    nav_counts: HashMap<&'static str, gtk::Label>,
    syncing_nav: Cell<bool>,
    sidebar_status_btn: gtk::Button,
    sidebar_status_dot: gtk::Box,
    sidebar_status_label: gtk::Label,
    toolbar_title: gtk::Label,
    toolbar_subtitle: gtk::Label,
    last_stats: RefCell<Option<OverviewStats>>,
    last_gh_env: RefCell<Option<GitHubEnvInfo>>,
    last_gh_watcher: Cell<WatcherServiceState>,
    smoke_test: bool,
    search: SearchWidgets,
    graph: Rc<GraphWidgets>,
    shared: SharedWidgets,
    history: HistoryWidgets,
    trash: TrashWidgets,
    claude: ClaudeWidgets,
    codex: CodexWidgets,
    opencode: OpenCodeWidgets,
    agy: AgyWidgets,
    github: GitHubPageWidgets,
    storage: StoragePageWidgets,
    config: ConfigWidgets,
    index: IndexWidgets,
}

fn empty_stats() -> OverviewStats {
    OverviewStats {
        total: 0,
        by_source: Default::default(),
        by_kind: Default::default(),
        index_path: String::new(),
        index_size: 0,
        index_mtime: 0.0,
        notes_count: 0,
        history_count: 0,
        trash_count: 0,
        backups_count: 0,
        recall_total: 0,
        recall_injected: 0,
        config_error: None,
    }
}

fn set_nav_count(lbl: Option<&gtk::Label>, count: usize) {
    let Some(l) = lbl else { return };
    if count > 0 {
        l.set_text(&count.to_string());
        l.set_visible(true);
    } else {
        l.set_text("");
        l.set_visible(false);
    }
}

fn format_short_date(ts: f64) -> String {
    let full = format_timestamp(ts);
    if full == "—" {
        return full;
    }
    full.get(0..16).unwrap_or(&full).to_string()
}

impl AppState {
    fn toast(&self, msg: &str) {
        let t = adw::Toast::new(msg);
        t.set_timeout(3);
        self.toast_overlay.add_toast(t);
    }

    fn show_error(&self, heading: &str, body: &str) {
        show_error_dialog(Some(&self.window), heading, body);
    }

    fn update_sidebar_counts(&self, stats: &OverviewStats) {
        set_nav_count(self.nav_counts.get("search"), stats.total);
        set_nav_count(self.nav_counts.get("shared"), stats.notes_count);
        set_nav_count(self.nav_counts.get("history"), stats.history_count);
        set_nav_count(self.nav_counts.get("trash"), stats.trash_count);
        set_nav_count(
            self.nav_counts.get("claude"),
            stats.by_source.get("claude").copied().unwrap_or(0),
        );
        set_nav_count(
            self.nav_counts.get("codex"),
            stats.by_source.get("codex").copied().unwrap_or(0),
        );
        set_nav_count(
            self.nav_counts.get("opencode"),
            stats.by_source.get("opencode").copied().unwrap_or(0),
        );
        set_nav_count(
            self.nav_counts.get("antigravity"),
            stats.by_source.get("antigravity").copied().unwrap_or(0),
        );

        self.sidebar_status_dot.remove_css_class("ok");
        self.sidebar_status_dot.remove_css_class("warn");
        if let Some(ref err) = stats.config_error {
            self.sidebar_status_dot.add_css_class("warn");
            self.sidebar_status_label.set_text("設定エラーあり");
            self.sidebar_status_btn.set_tooltip_text(Some(err));
        } else {
            self.sidebar_status_dot.add_css_class("ok");
            self.sidebar_status_label
                .set_text(&format!("索引済み · {} 件", stats.total));
            self.sidebar_status_btn
                .set_tooltip_text(Some("索引・接続診断・自動想起ログを開く"));
        }

        if self.stack.visible_child_name().as_deref() == Some("search") {
            self.toolbar_subtitle.set_text(&format!(
                "索引 {} 件 · 履歴 {} · ゴミ箱 {}",
                stats.total, stats.history_count, stats.trash_count
            ));
        }

        *self.last_stats.borrow_mut() = Some(stats.clone());
    }

    fn update_toolbar_meta(&self, page_id: &str) {
        let (title, subtitle) = page_meta(page_id);
        self.toolbar_title.set_text(title);
        if page_id == "search" {
            if let Some(ref stats) = *self.last_stats.borrow() {
                self.toolbar_subtitle.set_text(&format!(
                    "索引 {} 件 · 履歴 {} · ゴミ箱 {}",
                    stats.total, stats.history_count, stats.trash_count
                ));
                return;
            }
        }
        self.toolbar_subtitle.set_text(subtitle);
    }

    fn switch_to_page(self: &Rc<Self>, page_id: &str) {
        if let Some(row) = self.nav_rows.get(page_id) {
            let needs_select = self.sidebar_list.selected_row().as_ref() != Some(row);
            if needs_select {
                self.syncing_nav.set(true);
                self.sidebar_list.select_row(Some(row));
                self.syncing_nav.set(false);
            }
        }
        self.activate_page(page_id);
    }

    fn activate_page(self: &Rc<Self>, page_id: &str) {
        self.stack.set_visible_child_name(page_id);
        self.update_toolbar_meta(page_id);
        if self.split.is_collapsed() {
            self.split.set_show_sidebar(false);
        }
        match page_id {
            "search" => self.load_search_results(false),
            "graph" => self.load_graph_page(false),
            "shared" => self.load_shared_notes(),
            "history" => self.load_history_list(),
            "trash" => self.load_trash_list(),
            "claude" => self.load_claude_files(true),
            "codex" => self.load_codex_view(),
            "opencode" => self.load_opencode_sessions(),
            "antigravity" => self.load_antigravity_view(),
            "github" => self.activate_github_page(),
            "storage" => self.load_storage_page(),
            "config" => self.load_config_and_backups(),
            "index" => self.load_index_and_recall(),
            _ => {}
        }
    }

    fn activate_github_page(self: &Rc<Self>) {
        self.load_github_backup_ui();
        if !self.smoke_test && !self.github.env_loaded.get() && !self.github.busy.get() {
            self.run_github_env_refresh_async(false);
        }
    }

    fn load_graph_page(&self, force: bool) {
        if !force && !self.graph.dirty.get() && self.graph.loaded.get() {
            return;
        }
        let opts = self.graph.canvas.build_options();
        let data = self.store.build_graph(&opts).unwrap_or_default();
        let sel = self.graph.selected_id.borrow().clone();
        self.graph.canvas.set_graph(data, sel.as_deref());
        self.graph.dirty.set(false);
        self.graph.loaded.set(true);
    }

    fn open_doc_in_graph(self: &Rc<Self>, doc_id: &str) {
        self.switch_to_page("graph");
        self.load_graph_page(false);
        self.graph
            .canvas
            .set_local_graph(Some(doc_id.to_string()), Some(2));
    }

    fn open_doc_in_native_view(self: &Rc<Self>, doc_id: &str) {
        if let Some(stem) = doc_id.strip_prefix("shared:") {
            self.switch_to_page("shared");
            if !self.shared.filter_entry.text().is_empty() {
                self.shared.filter_entry.set_text("");
            }
            self.select_shared_note_by_stem(stem);
        } else if let Some(name) = doc_id.strip_prefix("unresolved:") {
            self.open_new_shared_note(
                "",
                "/etc/nixos",
                name,
                &format!("{name} に関する共有ノート"),
                "",
            );
        } else if !doc_id.starts_with("project:") {
            self.switch_to_page("search");
            self.search.source_dd.set_selected(0);
            self.search.kind_dd.set_selected(0);
            self.search.entry.set_text(doc_id);
            self.load_search_results(false);
            let pos = self
                .search
                .row_ids
                .borrow()
                .iter()
                .position(|id| id == doc_id);
            if let Some(idx) = pos {
                if let Some(row) = self.search.listbox.row_at_index(idx as i32) {
                    self.search.listbox.select_row(Some(&row));
                }
            }
        }
    }

    fn open_correction_for_doc(self: &Rc<Self>, d: &DocDetail) {
        let last_seg = d.id.rsplit('/').next().unwrap_or(&d.id);
        let short_seg: String = last_seg.chars().take(30).collect();
        let proj = if d.project.is_empty() {
            "/etc/nixos"
        } else {
            &d.project
        };
        let title = if d.title.is_empty() { &d.id } else { &d.title };
        self.open_new_shared_note(
            &d.id,
            proj,
            &format!("note-on-{short_seg}"),
            &format!("{title} に関する補足・訂正"),
            &format!("対象記憶: `{}` ({})\n\n## 訂正・補足内容\n\n", d.id, d.title),
        );
    }

    fn focus_current_search(self: &Rc<Self>) {
        let cur = self
            .stack
            .visible_child_name()
            .map(|s| s.to_string())
            .unwrap_or_else(|| "search".into());
        match cur.as_str() {
            "search" => {
                self.search.entry.grab_focus();
            }
            "graph" => {
                self.graph.settings_toggle.set_active(true);
                self.graph.settings_revealer.set_reveal_child(true);
                self.graph.filter_entry.grab_focus();
            }
            "shared" => {
                self.shared.filter_entry.grab_focus();
            }
            "history" => {
                self.history.filter_entry.grab_focus();
            }
            "trash" => {
                self.trash.filter_entry.grab_focus();
            }
            "claude" => {
                self.claude.search_entry.grab_focus();
            }
            "codex" => {
                self.codex.search_entry.grab_focus();
            }
            "opencode" => {
                self.opencode.search_entry.grab_focus();
            }
            "antigravity" => {
                self.agy.search_entry.grab_focus();
            }
            _ => {
                self.switch_to_page("search");
                self.search.entry.grab_focus();
            }
        }
    }

    fn trigger_save_current(&self) {
        let cur = self
            .stack
            .visible_child_name()
            .map(|s| s.to_string())
            .unwrap_or_default();
        match cur.as_str() {
            "search" => {
                if self.search.save_md_btn.is_visible() && self.search.save_md_btn.is_sensitive() {
                    self.search.save_md_btn.emit_clicked();
                }
            }
            "shared" => self.shared.save_btn.emit_clicked(),
            "claude" => {
                if self.claude.save_btn.is_sensitive() {
                    self.claude.save_btn.emit_clicked();
                }
            }
            "codex" => {
                if self.codex.save_btn.is_visible() && self.codex.save_btn.is_sensitive() {
                    self.codex.save_btn.emit_clicked();
                }
            }
            "antigravity" => {
                if self.agy.save_btn.is_visible() && self.agy.save_btn.is_sensitive() {
                    self.agy.save_btn.emit_clicked();
                }
            }
            "github" => self.github.save_only_btn.emit_clicked(),
            "config" => self.config.save_btn.emit_clicked(),
            _ => {}
        }
    }

    // ---- Search ----
    fn load_search_results(&self, refresh: bool) {
        let stats = self
            .store
            .get_overview_stats(refresh)
            .unwrap_or_else(|_| empty_stats());
        self.update_sidebar_counts(&stats);

        let src_codes = [
            None,
            Some("shared"),
            Some("claude"),
            Some("codex"),
            Some("opencode"),
            Some("antigravity"),
            Some("external"),
        ];
        let kind_codes = [
            None,
            Some("note"),
            Some("memory"),
            Some("summary"),
            Some("session"),
        ];
        let src = src_codes
            .get(self.search.source_dd.selected() as usize)
            .copied()
            .flatten();
        let kind = kind_codes
            .get(self.search.kind_dd.selected() as usize)
            .copied()
            .flatten();
        let q = self.search.entry.text().to_string();
        let hits = self
            .store
            .search_docs(&q, src, kind, 250, false)
            .unwrap_or_default();

        clear_listbox(&self.search.listbox);
        let mut ids = Vec::new();
        if hits.is_empty() {
            append_empty_row(&self.search.listbox, "一致する記憶が見つかりませんでした。");
        } else {
            for hit in hits {
                let row = gtk::ListBoxRow::new();
                let bx = make_box(true, 4, "");

                let title_text = if hit.title.is_empty() {
                    hit.id.as_str()
                } else {
                    hit.title.as_str()
                };
                bx.append(&make_row_head(title_text, &format_short_date(hit.updated)));

                if !hit.snippet.is_empty() {
                    let clean = hit.snippet.replace('\n', " ");
                    bx.append(&make_snippet_label(&clean));
                }

                let meta = make_box(false, 5, "");
                meta.append(&make_label(
                    source_label(&hit.source),
                    &format!("mm-badge {}", hit.source),
                    false,
                    false,
                    false,
                ));
                meta.append(&make_label(
                    kind_label(&hit.kind),
                    "mm-badge",
                    false,
                    false,
                    false,
                ));
                if !hit.corrected_by.is_empty() {
                    meta.append(&make_label("訂正あり", "mm-badge warn", false, false, false));
                }
                let id_lbl = make_label(&hit.id, "mm-muted mm-mono mm-row-id", false, false, true);
                id_lbl.set_hexpand(true);
                id_lbl.set_xalign(1.0);
                meta.append(&id_lbl);
                bx.append(&meta);

                row.set_child(Some(&bx));
                self.search.listbox.append(&row);
                ids.push(hit.id);
            }
        }
        *self.search.row_ids.borrow_mut() = ids;
        select_first_selectable(&self.search.listbox);
    }

    fn on_search_row_selected(&self, row: Option<&gtk::ListBoxRow>) {
        let Some(r) = row else { return };
        let idx = r.index();
        if idx < 0 {
            return;
        }
        let doc_id = {
            let ids = self.search.row_ids.borrow();
            let Some(id) = ids.get(idx as usize) else {
                return;
            };
            id.clone()
        };
        let Ok(Some(doc)) = self.store.get_doc(&doc_id) else {
            return;
        };
        self.search.detail_title.set_text(if doc.title.is_empty() {
            &doc.id
        } else {
            &doc.title
        });
        let mut meta_parts = vec![
            format!("ID: {}", doc.id),
            source_label(&doc.source).to_string(),
            kind_label(&doc.kind).to_string(),
            format!("更新: {}", format_timestamp(doc.updated)),
        ];
        if !doc.project.is_empty() {
            meta_parts.push(doc.project.clone());
        }
        if !doc.corrected_by.is_empty() {
            meta_parts.push(format!("訂正ノート: {}", doc.corrected_by.join(", ")));
        }
        if !doc.corrects.is_empty() {
            meta_parts.push(format!("訂正対象: {}", doc.corrects.join(", ")));
        }
        self.search.detail_meta.set_text(&meta_parts.join("  ·  "));
        self.search.detail_path.set_text(if doc.path.is_empty() {
            "所在地: —"
        } else {
            &doc.path
        });

        self.search.open_shared_btn.set_visible(doc.is_shared_note);
        self.search
            .save_md_btn
            .set_visible(doc.is_editable_md && !doc.is_shared_note);
        self.search
            .full_session_btn
            .set_visible(doc.kind == "session");
        self.search.graph_btn.set_sensitive(true);
        self.search.correct_btn.set_sensitive(true);

        let can_edit = doc.is_editable_md && !doc.is_shared_note;
        self.search.detail_tv.set_editable(can_edit);
        self.search.detail_tv.set_cursor_visible(can_edit);
        if can_edit {
            if let Some(ref rt) = doc.raw_text {
                set_textview_text(&self.search.detail_tv, rt);
            }
        } else {
            let head = if doc.description.is_empty() {
                String::new()
            } else {
                format!("【説明】 {}\n\n", doc.description)
            };
            set_textview_text(&self.search.detail_tv, &format!("{head}{}", doc.body));
        }
        *self.search.current_doc.borrow_mut() = Some(doc);
    }

    // ---- Shared Notes ----
    fn open_new_shared_note(
        self: &Rc<Self>,
        corrects_id: &str,
        project: &str,
        suggested_name: &str,
        suggested_desc: &str,
        suggested_body: &str,
    ) {
        self.switch_to_page("shared");
        self.reset_shared_editor(
            corrects_id,
            project,
            suggested_name,
            suggested_desc,
            suggested_body,
        );
    }

    fn reset_shared_editor(
        &self,
        corrects_id: &str,
        project: &str,
        suggested_name: &str,
        suggested_desc: &str,
        suggested_body: &str,
    ) {
        *self.shared.selected_stem.borrow_mut() = None;
        self.shared.raw_toggle.set_active(false);
        self.shared.inspector.set_visible(true);
        self.shared.name_entry.set_text(suggested_name);
        self.shared.desc_entry.set_text(suggested_desc);
        self.shared.type_dd.set_selected(2);
        self.shared.project_entry.set_text(project);
        self.shared.agent_entry.set_text("user");
        self.shared.corrects_entry.set_text(corrects_id);
        set_textview_text(&self.shared.body_tv, suggested_body);
        self.shared.meta_label.set_text(&format!(
            "新規作成モード — 保存すると {} に書き込まれます。",
            self.store.paths().notes().display()
        ));
        self.shared.graph_btn.set_sensitive(false);
        self.shared.forget_btn.set_sensitive(false);
        self.shared.view_hist_btn.set_sensitive(false);
    }

    fn load_shared_notes(&self) {
        let q = self.shared.filter_entry.text().to_string();
        let items = self.store.list_shared_notes(&q);
        clear_listbox(&self.shared.listbox);
        if items.is_empty() {
            append_empty_row(&self.shared.listbox, "共有ノートがありません。");
        } else {
            for item in &items {
                let row = gtk::ListBoxRow::new();
                let bx = make_box(true, 4, "");
                bx.append(&make_row_head(&item.name, &format_short_date(item.updated)));
                if !item.description.is_empty() {
                    bx.append(&make_snippet_label(&item.description));
                }
                let meta = make_box(false, 5, "");
                meta.append(&make_label(
                    &item.note_type,
                    "mm-badge shared",
                    false,
                    false,
                    false,
                ));
                meta.append(&make_label(&item.agent, "mm-badge", false, false, false));
                if !item.project.is_empty() {
                    let proj =
                        make_label(&item.project, "mm-muted mm-mono mm-row-id", false, false, true);
                    proj.set_hexpand(true);
                    proj.set_xalign(1.0);
                    meta.append(&proj);
                }
                bx.append(&meta);
                row.set_child(Some(&bx));
                self.shared.listbox.append(&row);
            }
        }
        *self.shared.items.borrow_mut() = items;
        if let Ok(stats) = self.store.get_overview_stats(false) {
            self.update_sidebar_counts(&stats);
        }
    }

    fn select_shared_note_by_stem(&self, stem: &str) {
        let pos = self
            .shared
            .items
            .borrow()
            .iter()
            .position(|it| it.stem == stem);
        if let Some(i) = pos {
            if let Some(row) = self.shared.listbox.row_at_index(i as i32) {
                self.shared.listbox.select_row(Some(&row));
            }
        }
    }

    fn on_shared_row_selected(&self, row: Option<&gtk::ListBoxRow>) {
        let Some(r) = row else { return };
        let idx = r.index();
        if idx < 0 {
            return;
        }
        let items = self.shared.items.borrow();
        let Some(item) = items.get(idx as usize) else {
            return;
        };
        *self.shared.selected_stem.borrow_mut() = Some(item.stem.clone());
        self.shared.name_entry.set_text(&item.name);
        self.shared.desc_entry.set_text(&item.description);
        let type_idx = NOTE_TYPES
            .iter()
            .position(|&t| t == item.note_type)
            .unwrap_or(2) as u32;
        self.shared.type_dd.set_selected(type_idx);
        self.shared.project_entry.set_text(&item.project);
        self.shared.agent_entry.set_text(&item.agent);
        self.shared.corrects_entry.set_text(&item.corrects.join(", "));
        if self.shared.raw_toggle.is_active() {
            set_textview_text(&self.shared.body_tv, &item.raw_text);
        } else {
            set_textview_text(&self.shared.body_tv, &item.body);
        }
        self.shared.meta_label.set_text(&format!(
            "{}  ·  更新 {}  ·  {}  ·  {}",
            item.id,
            format_timestamp(item.updated),
            format_bytes(item.size),
            item.path
        ));
        self.shared.graph_btn.set_sensitive(true);
        self.shared.forget_btn.set_sensitive(true);
        self.shared.view_hist_btn.set_sensitive(true);
    }

    // ---- History ----
    fn load_history_list(&self) {
        let q = self.history.filter_entry.text().to_string();
        let items = self.store.list_history(&q);
        clear_listbox(&self.history.listbox);
        *self.history.selected.borrow_mut() = None;
        self.history.restore_btn.set_sensitive(false);
        self.history.delete_btn.set_sensitive(false);
        if items.is_empty() {
            append_empty_row(&self.history.listbox, "変更履歴 (history/) はありません。");
        } else {
            for item in &items {
                let row = gtk::ListBoxRow::new();
                let bx = make_box(true, 4, "");
                bx.append(&make_row_head(&item.name, &format_short_date(item.timestamp)));
                let meta = make_box(false, 5, "");
                meta.append(&make_label(
                    &item.stem,
                    "mm-badge shared",
                    false,
                    false,
                    false,
                ));
                meta.append(&make_label(&item.agent, "mm-badge", false, false, false));
                let fn_lbl =
                    make_label(&item.filename, "mm-muted mm-mono mm-row-id", false, false, true);
                fn_lbl.set_hexpand(true);
                fn_lbl.set_xalign(1.0);
                meta.append(&fn_lbl);
                bx.append(&meta);
                row.set_child(Some(&bx));
                self.history.listbox.append(&row);
            }
        }
        *self.history.items.borrow_mut() = items;
        select_first_selectable(&self.history.listbox);
    }

    fn refresh_history_detail(&self) {
        let sel = self.history.selected.borrow().clone();
        let Some(item) = sel else {
            set_textview_text(&self.history.tv, "");
            return;
        };
        if self.history.diff_toggle.is_active() {
            if item.has_current && !item.diff_with_current.is_empty() {
                set_textview_text(&self.history.tv, &item.diff_with_current);
            } else if item.has_current {
                set_textview_text(&self.history.tv, "現在の共有ノートと完全に同一内容です。");
            } else {
                set_textview_text(&self.history.tv, "現在の notes/ に同名のノートはありません。");
            }
        } else {
            set_textview_text(&self.history.tv, &item.raw_text);
        }
    }

    // ---- Trash ----
    fn load_trash_list(&self) {
        let q = self.trash.filter_entry.text().to_string();
        let items = self.store.list_trash(&q);
        clear_listbox(&self.trash.listbox);
        *self.trash.selected.borrow_mut() = None;
        self.trash.restore_btn.set_sensitive(false);
        self.trash.delete_btn.set_sensitive(false);
        if items.is_empty() {
            append_empty_row(&self.trash.listbox, "ゴミ箱 (trash/) は空です。");
        } else {
            for item in &items {
                let row = gtk::ListBoxRow::new();
                let bx = make_box(true, 4, "");
                bx.append(&make_row_head(&item.name, &format_short_date(item.timestamp)));
                if !item.forgotten_reason.is_empty() {
                    bx.append(&make_snippet_label(&format!(
                        "理由: {}",
                        item.forgotten_reason
                    )));
                }
                let meta = make_box(false, 5, "");
                meta.append(&make_label(
                    &item.stem,
                    "mm-badge warn",
                    false,
                    false,
                    false,
                ));
                meta.append(&make_label(
                    &item.forgotten_by,
                    "mm-badge",
                    false,
                    false,
                    false,
                ));
                bx.append(&meta);
                row.set_child(Some(&bx));
                self.trash.listbox.append(&row);
            }
        }
        *self.trash.items.borrow_mut() = items;
        select_first_selectable(&self.trash.listbox);
    }

    // ---- Claude ----
    fn load_claude_files(&self, rebuild_projects: bool) {
        if rebuild_projects {
            self.claude.reloading_dd.set(true);
            let slugs = self.store.list_claude_projects();
            let labels: Vec<String> = std::iter::once("すべてのプロジェクト".to_string())
                .chain(slugs.iter().cloned())
                .collect();
            let refs: Vec<&str> = labels.iter().map(|s| s.as_str()).collect();
            self.claude
                .project_dd
                .set_model(Some(&gtk::StringList::new(&refs)));
            *self.claude.project_slugs.borrow_mut() = slugs;
            self.claude.reloading_dd.set(false);
        }
        let sel_idx = self.claude.project_dd.selected() as usize;
        let slug = if sel_idx == 0 {
            String::new()
        } else {
            self.claude
                .project_slugs
                .borrow()
                .get(sel_idx - 1)
                .cloned()
                .unwrap_or_default()
        };
        let q = self.claude.search_entry.text().to_string();
        let items = self.store.list_claude_files(&slug, &q);
        clear_listbox(&self.claude.listbox);
        *self.claude.selected.borrow_mut() = None;
        self.claude.save_btn.set_sensitive(false);
        self.claude.copy_btn.set_sensitive(false);
        self.claude.delete_btn.set_sensitive(false);

        if items.is_empty() {
            append_empty_row(
                &self.claude.listbox,
                "Claude Code の記憶ファイルが見つかりません。",
            );
        } else {
            for item in &items {
                let row = gtk::ListBoxRow::new();
                let bx = make_box(true, 4, "");
                bx.append(&make_row_head(&item.title, &format_short_date(item.updated)));
                let meta = make_box(false, 5, "");
                meta.append(&make_label(
                    &item.project,
                    "mm-badge claude",
                    false,
                    false,
                    false,
                ));
                if item.is_index {
                    meta.append(&make_label("目次", "mm-badge warn", false, false, false));
                }
                let fn_lbl = make_label(
                    &format!("{} · {}", item.filename, format_bytes(item.size)),
                    "mm-muted mm-mono mm-row-id",
                    false,
                    false,
                    true,
                );
                fn_lbl.set_hexpand(true);
                fn_lbl.set_xalign(1.0);
                meta.append(&fn_lbl);
                bx.append(&meta);
                row.set_child(Some(&bx));
                self.claude.listbox.append(&row);
            }
        }
        *self.claude.items.borrow_mut() = items;
        select_first_selectable(&self.claude.listbox);
    }

    // ---- Codex ----
    fn load_codex_view(&self) {
        let mode_idx = self.codex.mode_dd.selected();
        let q = self.codex.search_entry.text().to_string();
        clear_listbox(&self.codex.listbox);
        *self.codex.selected.borrow_mut() = None;
        let mut rows = Vec::new();

        if mode_idx == 4 {
            let hits = self
                .store
                .search_docs(&q, Some("codex"), Some("session"), 200, false)
                .unwrap_or_default();
            if hits.is_empty() {
                append_empty_row(&self.codex.listbox, "該当する Codex 会話スレッドはありません。");
            } else {
                for hit in hits {
                    let row = gtk::ListBoxRow::new();
                    let bx = make_box(true, 4, "");
                    bx.append(&make_row_head(&hit.title, &format_short_date(hit.updated)));
                    let meta = make_box(false, 5, "");
                    meta.append(&make_label(
                        "state_*.sqlite",
                        "mm-badge codex",
                        false,
                        false,
                        false,
                    ));
                    let id_lbl =
                        make_label(&hit.id, "mm-muted mm-mono mm-row-id", false, false, true);
                    id_lbl.set_hexpand(true);
                    id_lbl.set_xalign(1.0);
                    meta.append(&id_lbl);
                    bx.append(&meta);
                    row.set_child(Some(&bx));
                    self.codex.listbox.append(&row);
                    rows.push(CodexRow::Thread(hit));
                }
            }
        } else {
            let mut files = match mode_idx {
                1 => self.store.list_codex_files("core", &q),
                2 => {
                    let mut f = self.store.list_codex_files("notes", &q);
                    f.extend(self.store.list_codex_files("skills", &q));
                    f
                }
                3 => self.store.list_codex_files("rollout", &q),
                _ => self.store.list_codex_files("", &q),
            };
            files.truncate(250);
            if files.is_empty() {
                append_empty_row(
                    &self.codex.listbox,
                    "該当する Codex Markdown ファイルはありません。",
                );
            } else {
                for f in files {
                    let row = gtk::ListBoxRow::new();
                    let bx = make_box(true, 4, "");
                    bx.append(&make_row_head(&f.title, &format_short_date(f.updated)));
                    let meta = make_box(false, 5, "");
                    meta.append(&make_label(
                        &f.root_label,
                        "mm-badge codex",
                        false,
                        false,
                        false,
                    ));
                    meta.append(&make_label(&f.category, "mm-badge", false, false, false));
                    let rp_lbl = make_label(
                        &format!("{} · {}", f.relative_path, format_bytes(f.size)),
                        "mm-muted mm-mono mm-row-id",
                        false,
                        false,
                        true,
                    );
                    rp_lbl.set_hexpand(true);
                    rp_lbl.set_xalign(1.0);
                    meta.append(&rp_lbl);
                    bx.append(&meta);
                    row.set_child(Some(&bx));
                    self.codex.listbox.append(&row);
                    rows.push(CodexRow::File(f));
                }
            }
        }
        *self.codex.rows.borrow_mut() = rows;
        select_first_selectable(&self.codex.listbox);
    }

    // ---- OpenCode ----
    fn load_opencode_sessions(&self) {
        let q = self.opencode.search_entry.text().to_string();
        let hits = self
            .store
            .search_docs(&q, Some("opencode"), None, 200, false)
            .unwrap_or_default();
        clear_listbox(&self.opencode.listbox);
        *self.opencode.selected.borrow_mut() = None;
        self.opencode.copy_btn.set_sensitive(false);

        if hits.is_empty() {
            append_empty_row(&self.opencode.listbox, "OpenCode の会話が見つかりません。");
        } else {
            for hit in &hits {
                let row = gtk::ListBoxRow::new();
                let bx = make_box(true, 4, "");
                let title = if hit.title.is_empty() {
                    hit.id.as_str()
                } else {
                    hit.title.as_str()
                };
                bx.append(&make_row_head(title, &format_short_date(hit.updated)));
                let meta = make_box(false, 5, "");
                meta.append(&make_label(
                    "opencode.db",
                    "mm-badge opencode",
                    false,
                    false,
                    false,
                ));
                if !hit.project.is_empty() {
                    let proj =
                        make_label(&hit.project, "mm-muted mm-mono mm-row-id", false, false, true);
                    proj.set_hexpand(true);
                    proj.set_xalign(1.0);
                    meta.append(&proj);
                }
                bx.append(&meta);
                row.set_child(Some(&bx));
                self.opencode.listbox.append(&row);
            }
        }
        *self.opencode.hits.borrow_mut() = hits;
        select_first_selectable(&self.opencode.listbox);
    }

    fn refresh_opencode_detail(&self) {
        let sel = self.opencode.selected.borrow().clone();
        let Some(hit) = sel else {
            set_textview_text(&self.opencode.tv, "");
            return;
        };
        if self.opencode.full_toggle.is_active() {
            set_textview_text(
                &self.opencode.tv,
                &self.store.get_full_session_transcript(&hit.id),
            );
        } else if let Ok(Some(doc)) = self.store.get_doc(&hit.id) {
            set_textview_text(&self.opencode.tv, &doc.body);
        }
    }

    // ---- Antigravity ----
    fn load_antigravity_view(&self) {
        let mode_idx = self.agy.mode_dd.selected();
        let q = self.agy.search_entry.text().to_string();
        clear_listbox(&self.agy.listbox);
        *self.agy.selected.borrow_mut() = None;
        let mut rows = Vec::new();

        if mode_idx == 1 {
            let hits = self
                .store
                .search_docs(&q, Some("antigravity"), Some("session"), 200, false)
                .unwrap_or_default();
            for h in hits {
                let row = gtk::ListBoxRow::new();
                let bx = make_box(true, 4, "");
                let title = if h.title.is_empty() {
                    h.id.as_str()
                } else {
                    h.title.as_str()
                };
                bx.append(&make_row_head(title, &format_short_date(h.updated)));
                let meta = make_box(false, 5, "");
                meta.append(&make_label(
                    "会話記録",
                    "mm-badge antigravity",
                    false,
                    false,
                    false,
                ));
                let id_lbl = make_label(&h.id, "mm-muted mm-mono mm-row-id", false, false, true);
                id_lbl.set_hexpand(true);
                id_lbl.set_xalign(1.0);
                meta.append(&id_lbl);
                bx.append(&meta);
                row.set_child(Some(&bx));
                self.agy.listbox.append(&row);
                rows.push(AgyRow::Session(h));
            }
        } else if mode_idx == 2 || mode_idx == 3 {
            let want_cat = if mode_idx == 2 {
                "artifact"
            } else {
                "knowledge"
            };
            let md_items: Vec<AgyMdItem> = self
                .store
                .list_antigravity_md_files(&q)
                .into_iter()
                .filter(|it| it.category == want_cat)
                .take(250)
                .collect();
            for item in md_items {
                let row = gtk::ListBoxRow::new();
                let bx = make_box(true, 4, "");
                bx.append(&make_row_head(&item.title, ""));
                let meta = make_box(false, 5, "");
                meta.append(&make_label(
                    &item.root_label,
                    "mm-badge antigravity",
                    false,
                    false,
                    false,
                ));
                meta.append(&make_label(
                    &item.category,
                    "mm-badge",
                    false,
                    false,
                    false,
                ));
                let fn_lbl = make_label(
                    &format!("{} · {}", item.conversation_id, item.filename),
                    "mm-muted mm-mono mm-row-id",
                    false,
                    false,
                    true,
                );
                fn_lbl.set_hexpand(true);
                fn_lbl.set_xalign(1.0);
                meta.append(&fn_lbl);
                bx.append(&meta);
                row.set_child(Some(&bx));
                self.agy.listbox.append(&row);
                rows.push(AgyRow::Md(item));
            }
        } else {
            let hits = self
                .store
                .search_docs(&q, Some("antigravity"), None, 200, false)
                .unwrap_or_default();
            let md_by_path: HashMap<String, AgyMdItem> = self
                .store
                .list_antigravity_md_files(&q)
                .into_iter()
                .map(|m| (m.path.clone(), m))
                .collect();
            for h in hits {
                let row = gtk::ListBoxRow::new();
                let bx = make_box(true, 4, "");
                let title = if h.title.is_empty() {
                    h.id.as_str()
                } else {
                    h.title.as_str()
                };
                bx.append(&make_row_head(title, &format_short_date(h.updated)));
                let meta = make_box(false, 5, "");
                meta.append(&make_label(
                    kind_label(&h.kind),
                    "mm-badge antigravity",
                    false,
                    false,
                    false,
                ));
                let id_lbl = make_label(&h.id, "mm-muted mm-mono mm-row-id", false, false, true);
                id_lbl.set_hexpand(true);
                id_lbl.set_xalign(1.0);
                meta.append(&id_lbl);
                bx.append(&meta);
                row.set_child(Some(&bx));
                self.agy.listbox.append(&row);
                if let Some(m) = md_by_path.get(&h.path) {
                    rows.push(AgyRow::Md(m.clone()));
                } else {
                    rows.push(AgyRow::Session(h));
                }
            }
        }
        if rows.is_empty() {
            append_empty_row(&self.agy.listbox, "該当する Antigravity の記憶はありません。");
        }
        *self.agy.rows.borrow_mut() = rows;
        select_first_selectable(&self.agy.listbox);
    }

    fn refresh_agy_detail(&self) {
        let sel = self.agy.selected.borrow().clone();
        match sel {
            None => set_textview_text(&self.agy.tv, ""),
            Some(AgyRow::Md(item)) => set_textview_text(&self.agy.tv, &item.raw_text),
            Some(AgyRow::Session(h)) => {
                if self.agy.full_toggle.is_active() {
                    set_textview_text(
                        &self.agy.tv,
                        &self.store.get_full_session_transcript(&h.id),
                    );
                } else if let Ok(Some(doc)) = self.store.get_doc(&h.id) {
                    set_textview_text(&self.agy.tv, &doc.body);
                }
            }
        }
    }

    // ---- Config & Backups ----
    fn load_config_and_backups(&self) {
        let cfg = self.store.get_config();
        if !cfg.valid {
            self.config
                .status_label
                .set_text(&format!("設定エラー: {}", cfg.error.unwrap_or_default()));
        } else if cfg.exists {
            self.config
                .status_label
                .set_text(&format!("設定ファイル: {}（有効）", cfg.path));
        } else {
            self.config
                .status_label
                .set_text(&format!("設定ファイル: {}（未作成・既定ですべて共有）", cfg.path));
        }
        for (src, sw) in &self.config.source_switches {
            sw.set_active(!cfg.exclude_sources.iter().any(|x| x == src));
        }
        set_textview_text(&self.config.projects_tv, &cfg.exclude_projects.join("\n"));
        self.load_github_backup_ui();

        let sinfo = self.store.get_storage_info();
        for cls in ["shared", "warn"] {
            self.config.storage_link_badge.remove_css_class(cls);
        }
        if sinfo.is_custom {
            self.config.storage_link_badge.set_text("カスタム保存先");
            self.config.storage_link_badge.add_css_class("shared");
        } else {
            self.config.storage_link_badge.set_text("既定");
        }
        self.config.storage_link_summary.set_text(&format!(
            "保存先: {}  ·  外部記憶フォルダ {} 件",
            sinfo.current_data_dir, sinfo.custom_sources_count
        ));
        self.config.backups_path_label.set_text(&format!(
            "所在地: {}（install が書き換えた各ツールの設定や Markdown 編集前の写し）",
            self.store.paths().backups().display()
        ));

        let exp_counts = self.store.get_export_counts();
        let cfg_text = if exp_counts.config_exists {
            "あり"
        } else {
            "なし"
        };
        self.config.export_summary_label.set_text(&format!(
            "共有ノート {} 件・変更履歴 {} 件・ゴミ箱 {} 件・除外設定 {} を JSON ファイルへ書き出します",
            exp_counts.notes, exp_counts.history, exp_counts.trash, cfg_text
        ));

        let backups = self.store.list_backups();
        clear_listbox(&self.config.backup_listbox);
        *self.config.selected_backup.borrow_mut() = None;
        self.config.backup_restore_btn.set_sensitive(false);
        if backups.is_empty() {
            append_empty_row(
                &self.config.backup_listbox,
                "バックアップ (backups/) はありません。",
            );
        } else {
            for bkp in &backups {
                let row = gtk::ListBoxRow::new();
                let bx = make_box(true, 4, "");
                bx.append(&make_row_head(
                    &bkp.original_name,
                    &format_short_date(bkp.timestamp),
                ));
                let meta = make_box(false, 5, "");
                meta.append(&make_label(
                    &bkp.agent,
                    &format!("mm-badge {}", bkp.agent),
                    false,
                    false,
                    false,
                ));
                let fn_lbl = make_label(
                    &format!("{} · {}", bkp.filename, format_bytes(bkp.size)),
                    "mm-muted mm-mono mm-row-id",
                    false,
                    false,
                    true,
                );
                fn_lbl.set_hexpand(true);
                fn_lbl.set_xalign(1.0);
                meta.append(&fn_lbl);
                bx.append(&meta);
                row.set_child(Some(&bx));
                self.config.backup_listbox.append(&row);
            }
        }
        *self.config.backups.borrow_mut() = backups;
        select_first_selectable(&self.config.backup_listbox);
    }

    fn refresh_backup_detail(&self) {
        let sel = self.config.selected_backup.borrow().clone();
        let Some(bkp) = sel else {
            set_textview_text(&self.config.backup_tv, "");
            return;
        };
        if self.config.backup_diff_toggle.is_active() {
            if bkp.live_exists && !bkp.diff_with_live.is_empty() {
                set_textview_text(&self.config.backup_tv, &bkp.diff_with_live);
            } else if bkp.live_exists {
                set_textview_text(
                    &self.config.backup_tv,
                    "現在のファイルと完全に同一内容です。",
                );
            } else {
                set_textview_text(
                    &self.config.backup_tv,
                    "復元先の現在のファイルはまだ存在しません。",
                );
            }
        } else {
            set_textview_text(&self.config.backup_tv, &bkp.content);
        }
    }

    // ---- Index & Recall ----
    fn load_index_and_recall(&self) {
        if let Ok(stats) = self.store.get_overview_stats(false) {
            self.index.metric_total.set_text(&format!("{} 件", stats.total));
            self.index
                .metric_size
                .set_text(&format!("サイズ {}", format_bytes(stats.index_size)));
            self.index
                .metric_notes
                .set_text(&format!("{} 件", stats.notes_count));
            self.index.metric_hist_trash.set_text(&format!(
                "履歴 {} · ゴミ箱 {}",
                stats.history_count, stats.trash_count
            ));
            self.index
                .metric_recall
                .set_text(&format!("{} 件", stats.recall_injected));
            self.index
                .metric_recall_sub
                .set_text(&format!("全 {} 件中 注入", stats.recall_total));
            self.index
                .metric_updated
                .set_text(&format_short_date(stats.index_mtime));
            self.update_sidebar_counts(&stats);
        }

        clear_box(&self.index.doctor_box);
        if let Ok(doctors) = self.store.get_doctor_status() {
            for doc in doctors {
                let row = make_box(false, 10, "mm-settings-row");
                let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                dot.add_css_class("mm-dot");
                dot.add_css_class(&doc.agent);
                dot.set_valign(gtk::Align::Center);
                row.append(&dot);

                let left = make_box(true, 2, "");
                left.set_hexpand(true);
                left.append(&make_label(
                    doc.label,
                    "mm-settings-row-title",
                    false,
                    false,
                    true,
                ));
                if !doc.status.notes.is_empty() {
                    left.append(&make_label(
                        &doc.status.notes.join(" / "),
                        "mm-muted",
                        true,
                        false,
                        false,
                    ));
                }
                row.append(&left);

                let badges = make_box(false, 6, "");
                badges.set_valign(gtk::Align::Center);
                badges.append(&make_label(
                    if doc.status.rule {
                        "規則: OK"
                    } else {
                        "規則: 未設定"
                    },
                    if doc.status.rule {
                        "mm-badge shared"
                    } else {
                        "mm-badge warn"
                    },
                    false,
                    false,
                    false,
                ));
                badges.append(&make_label(
                    if doc.status.mcp {
                        "MCP: OK"
                    } else {
                        "MCP: 未設定"
                    },
                    if doc.status.mcp {
                        "mm-badge shared"
                    } else {
                        "mm-badge warn"
                    },
                    false,
                    false,
                    false,
                ));
                let hook_lbl = if doc.agent == "opencode" {
                    "フック: 非対応"
                } else if doc.status.hook {
                    "フック: OK"
                } else {
                    "フック: 未設定"
                };
                badges.append(&make_label(
                    hook_lbl,
                    if doc.status.hook {
                        "mm-badge shared"
                    } else {
                        "mm-badge"
                    },
                    false,
                    false,
                    false,
                ));
                row.append(&badges);
                self.index.doctor_box.append(&row);
            }
        }

        let only_inj = self.index.recall_only_injected.is_active();
        let entries = self.store.list_recall_log(300, only_inj);
        clear_listbox(&self.index.recall_listbox);
        if entries.is_empty() {
            append_empty_row(
                &self.index.recall_listbox,
                "該当する自動想起ログはありません。",
            );
        } else {
            for entry in entries.into_iter().take(150) {
                let row = gtk::ListBoxRow::new();
                row.set_activatable(false);
                let bx = make_box(false, 8, "");
                let ts = make_label(&entry.local_time, "mm-muted mm-mono", false, false, false);
                ts.set_valign(gtk::Align::Center);
                bx.append(&ts);
                let ag = make_label(
                    &entry.agent,
                    &format!("mm-badge {}", entry.agent),
                    false,
                    false,
                    false,
                );
                ag.set_valign(gtk::Align::Center);
                bx.append(&ag);
                let summary = if entry.items.is_empty() {
                    "注入なし".to_string()
                } else {
                    entry
                        .items
                        .iter()
                        .map(|it| format!("{} ({:.2})", it.id, it.coverage))
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                let lbl = make_label(&summary, "mm-mono", true, true, false);
                lbl.set_hexpand(true);
                lbl.set_valign(gtk::Align::Center);
                bx.append(&lbl);
                row.set_child(Some(&bx));
                self.index.recall_listbox.append(&row);
            }
        }
    }

    // ---- Export / Import Dialogs ----
    fn open_export_dialog(self: &Rc<Self>) {
        let counts = self.store.get_export_counts();
        let dlg = adw::AlertDialog::new(
            Some("共有記憶をエクスポート"),
            Some("書き出すデータを選択してください。出力ファイルは権限 0600 の JSON として保存されます。"),
        );
        let bx = make_box(true, 8, "");

        let chk_notes = gtk::CheckButton::with_label(&format!("共有ノート ({} 件)", counts.notes));
        chk_notes.set_active(counts.notes > 0);
        let chk_hist = gtk::CheckButton::with_label(&format!("変更履歴 ({} 件)", counts.history));
        chk_hist.set_active(counts.history > 0);
        let chk_trash = gtk::CheckButton::with_label(&format!("ゴミ箱 ({} 件)", counts.trash));
        chk_trash.set_active(counts.trash > 0);
        let cfg_label = if counts.config_exists {
            "除外設定 (config.json)"
        } else {
            "除外設定 (config.json — 未作成)"
        };
        let chk_cfg = gtk::CheckButton::with_label(cfg_label);
        chk_cfg.set_active(counts.config_exists);
        chk_cfg.set_sensitive(counts.config_exists);

        bx.append(&chk_notes);
        bx.append(&chk_hist);
        bx.append(&chk_trash);
        bx.append(&chk_cfg);
        dlg.set_extra_child(Some(&bx));

        dlg.add_response("cancel", "キャンセル");
        dlg.add_response("export", "保存先を選択…");
        dlg.set_response_appearance("export", adw::ResponseAppearance::Suggested);
        dlg.set_default_response(Some("export"));

        let s = self.clone();
        dlg.connect_response(None, move |_, resp| {
            if resp != "export" {
                return;
            }
            let opts = ExportOptions {
                include_notes: chk_notes.is_active(),
                include_history: chk_hist.is_active(),
                include_trash: chk_trash.is_active(),
                include_config: chk_cfg.is_active() && chk_cfg.is_sensitive(),
                note_names: Vec::new(),
                project_prefix: None,
            };
            if !opts.include_notes
                && !opts.include_history
                && !opts.include_trash
                && !opts.include_config
            {
                s.toast("エクスポート対象を 1 つ以上選択してください");
                return;
            }
            let (filters, json_filter) = make_export_file_filters();
            let initial_name = format!(
                "agent-memory-export-{}.json",
                chrono::Local::now().format("%Y%m%d-%H%M%S")
            );
            let chooser = gtk::FileDialog::builder()
                .title("共有記憶をエクスポート")
                .initial_name(&initial_name)
                .filters(&filters)
                .default_filter(&json_filter)
                .build();
            let s2 = s.clone();
            chooser.save(
                Some(&s.window),
                None::<&gtk::gio::Cancellable>,
                move |res| {
                    let Ok(file) = res else {
                        return;
                    };
                    let Some(path) = file.path() else {
                        s2.show_error(
                            "エクスポートエラー",
                            "ローカルの保存先ファイルを選択してください。",
                        );
                        return;
                    };
                    match s2.store.export_memory_bundle(&path, &opts) {
                        Ok(rep) => {
                            let fname = path
                                .file_name()
                                .and_then(|x| x.to_str())
                                .unwrap_or("export.json");
                            s2.toast(&format!(
                                "エクスポートしました: {fname} (ノート {} / 履歴 {} / ゴミ箱 {})",
                                rep.notes, rep.history, rep.trash
                            ));
                        }
                        Err(e) => s2.show_error("エクスポートエラー", &e.to_string()),
                    }
                },
            );
        });
        dlg.present(Some(&self.window));
    }

    fn open_import_dialog(self: &Rc<Self>) {
        let (filters, json_filter) = make_export_file_filters();
        let chooser = gtk::FileDialog::builder()
            .title("エクスポートした記憶データを選択")
            .filters(&filters)
            .default_filter(&json_filter)
            .build();
        let s = self.clone();
        chooser.open(
            Some(&self.window),
            None::<&gtk::gio::Cancellable>,
            move |res| {
                let Ok(file) = res else {
                    return;
                };
                let Some(path) = file.path() else {
                    s.show_error(
                        "インポートエラー",
                        "ローカルの JSON ファイルを選択してください。",
                    );
                    return;
                };
                let (bundle, preview) = match s.store.inspect_import_bundle(&path) {
                    Ok(pair) => pair,
                    Err(e) => {
                        s.show_error("インポートファイルエラー", &e.to_string());
                        return;
                    }
                };
                let fname = path
                    .file_name()
                    .and_then(|x| x.to_str())
                    .unwrap_or("import.json")
                    .to_string();
                let cfg_summary = if preview.has_config {
                    if preview.local_config_exists {
                        "あり（既存あり）"
                    } else {
                        "あり（新規）"
                    }
                } else {
                    "なし"
                };
                let body = format!(
                    "ファイル: {fname}\n書き出し日時: {}\n\n\
                     共有ノート 計 {} 件（新規 {} / 競合 {} / 同一 {}）\n\
                     変更履歴 計 {} 件（新規 {} / 競合 {}）\n\
                     ゴミ箱 計 {} 件（新規 {} / 競合 {}）\n\
                     除外設定: {cfg_summary}",
                    preview.exported_at,
                    preview.total_notes,
                    preview.notes_new,
                    preview.notes_conflict,
                    preview.notes_unchanged,
                    preview.total_history,
                    preview.history_new,
                    preview.history_conflict,
                    preview.total_trash,
                    preview.trash_new,
                    preview.trash_conflict,
                );

                let dlg = adw::AlertDialog::new(Some("記憶データをインポートしますか？"), Some(&body));
                let bx = make_box(true, 8, "");

                let chk_notes =
                    gtk::CheckButton::with_label(&format!("共有ノート ({} 件)", preview.total_notes));
                chk_notes.set_active(preview.total_notes > 0);
                chk_notes.set_sensitive(preview.total_notes > 0);

                let chk_hist =
                    gtk::CheckButton::with_label(&format!("変更履歴 ({} 件)", preview.total_history));
                chk_hist.set_active(preview.total_history > 0);
                chk_hist.set_sensitive(preview.total_history > 0);

                let chk_trash =
                    gtk::CheckButton::with_label(&format!("ゴミ箱 ({} 件)", preview.total_trash));
                chk_trash.set_active(preview.total_trash > 0);
                chk_trash.set_sensitive(preview.total_trash > 0);

                let chk_cfg = gtk::CheckButton::with_label(if preview.has_config {
                    if preview.local_config_exists {
                        "除外設定 (config.json — 既存設定あり)"
                    } else {
                        "除外設定 (config.json)"
                    }
                } else {
                    "除外設定 (config.json — ファイルに含まれません)"
                });
                chk_cfg.set_active(preview.has_config && !preview.local_config_exists);
                chk_cfg.set_sensitive(preview.has_config);

                let conflict_lbl = make_label("重複時の処理:", "mm-field-label", false, false, false);
                conflict_lbl.set_xalign(0.0);
                let conflict_dd = gtk::DropDown::from_strings(&[
                    "既存のノートをスキップ（安全・既定）",
                    "既存のノートを上書き（旧版を履歴へ退避）",
                    "別名で追加（-imported を付与）",
                ]);
                conflict_dd.add_css_class("mm-filter-dd");

                bx.append(&chk_notes);
                bx.append(&chk_hist);
                bx.append(&chk_trash);
                bx.append(&chk_cfg);
                bx.append(&conflict_lbl);
                bx.append(&conflict_dd);
                dlg.set_extra_child(Some(&bx));

                dlg.add_response("cancel", "キャンセル");
                dlg.add_response("import", "インポート");
                dlg.set_response_appearance("import", adw::ResponseAppearance::Suggested);
                dlg.set_default_response(Some("import"));

                let s2 = s.clone();
                dlg.connect_response(None, move |_, resp| {
                    if resp != "import" {
                        return;
                    }
                    let conflict = match conflict_dd.selected() {
                        1 => ConflictPolicy::Overwrite,
                        2 => ConflictPolicy::Rename,
                        _ => ConflictPolicy::Skip,
                    };
                    let opts = ImportOptions {
                        include_notes: chk_notes.is_active() && chk_notes.is_sensitive(),
                        include_history: chk_hist.is_active() && chk_hist.is_sensitive(),
                        include_trash: chk_trash.is_active() && chk_trash.is_sensitive(),
                        include_config: chk_cfg.is_active() && chk_cfg.is_sensitive(),
                        conflict,
                        dry_run: false,
                        reindex: true,
                    };
                    if !opts.include_notes
                        && !opts.include_history
                        && !opts.include_trash
                        && !opts.include_config
                    {
                        s2.toast("インポート対象を 1 つ以上選択してください");
                        return;
                    }
                    match s2.store.import_memory_bundle(&bundle, &opts) {
                        Ok(rep) => {
                            let idx_part = rep
                                .indexed_total
                                .map(|n| format!("・索引 {n} 件"))
                                .unwrap_or_default();
                            s2.toast(&format!(
                                "インポート完了: ノート 追加{} / 上書き{} / 別名{} / 同一{} / スキップ{}{idx_part}",
                                rep.notes.added,
                                rep.notes.overwritten,
                                rep.notes.renamed,
                                rep.notes.unchanged,
                                rep.notes.skipped
                            ));
                            let cur = s2
                                .stack
                                .visible_child_name()
                                .map(|g| g.to_string())
                                .unwrap_or_else(|| "search".into());
                            s2.graph.dirty.set(true);
                            s2.activate_page(&cur);
                            if let Ok(stats) = s2.store.get_overview_stats(false) {
                                s2.update_sidebar_counts(&stats);
                            }
                        }
                        Err(e) => s2.show_error("インポートエラー", &e.to_string()),
                    }
                });
                dlg.present(Some(&s.window));
            },
        );
    }

    // ---- GitHub Backup UI & Async Actions ----
    fn load_github_backup_ui(&self) {
        let (cfg, cfg_err) = match self.store.get_github_config() {
            Ok(c) => (c, None),
            Err(e) => (GitHubBackupConfig::default(), Some(e.to_string())),
        };
        self.github.enabled_switch.set_active(cfg.enabled);
        self.github.auto_switch.set_active(cfg.auto_backup);
        self.github.repo_entry.set_text(&cfg.repo);
        self.github.branch_entry.set_text(&cfg.branch);
        self.github.secret_policy_dd.set_selected(match cfg.tool_secret_policy {
            ToolSecretPolicy::Redact => 0,
            ToolSecretPolicy::Abort => 1,
        });
        self.github.chk_shared_notes.set_active(cfg.include_shared_notes);
        self.github.chk_history.set_active(cfg.include_history);
        self.github.chk_trash.set_active(cfg.include_trash);
        self.github.chk_config.set_active(cfg.include_config);
        self.github.chk_claude.set_active(cfg.include_claude_md);
        self.github.chk_codex.set_active(cfg.include_codex_md);
        self.github
            .chk_antigravity
            .set_active(cfg.include_antigravity_md);
        self.github
            .debounce_secs
            .set(cfg.watch_debounce_secs.clamp(1, 60));

        let st = self.store.get_github_status();
        let env_ref = self.last_gh_env.borrow();
        let watcher = self.last_gh_watcher.get();
        let cur_paths = self.store.paths();
        let config_exists = cur_paths.github_config().is_file();
        self.github.paths_caption_label.set_text(&format!(
            "設定ファイル: {}  ·  ミラー作業領域: {}",
            cur_paths.github_config().display(),
            cur_paths.github_mirror_dir().display(),
        ));

        let summary = compute_guide_summary(
            config_exists,
            &cfg,
            cfg_err.as_deref(),
            &st,
            env_ref.as_ref(),
        );

        for cls in ["shared", "warn", "project"] {
            self.github.hero_badge.remove_css_class(cls);
            self.config.gh_link_badge.remove_css_class(cls);
        }
        self.github.hero_badge.set_text(&summary.overall_badge_text);
        self.config
            .gh_link_badge
            .set_text(&summary.overall_badge_text);
        if !summary.overall_badge_class.is_empty() {
            self.github
                .hero_badge
                .add_css_class(summary.overall_badge_class);
            self.config
                .gh_link_badge
                .add_css_class(summary.overall_badge_class);
        }
        self.github.hero_subtitle.set_text(&summary.headline);
        self.config.gh_link_summary.set_text(&summary.headline);

        self.github.intro_box.set_visible(!summary.all_done);
        self.github
            .public_warn_box
            .set_visible(summary.public_repo_warning);

        if !self.github.busy.get() {
            let has_web = summary.web_url.is_some();
            self.github.hero_open_web_btn.set_sensitive(has_web);
            self.github.open_web_btn.set_sensitive(has_web);
            self.github.unlink_btn.set_sensitive(config_exists);
            set_button_emphasis(
                &self.github.login_btn,
                summary.step1_state == StepState::Current,
            );
            set_button_emphasis(
                &self.github.create_private_btn,
                summary.step2_state == StepState::Current,
            );
        }

        apply_step_visuals(
            "1",
            summary.step1_state,
            &summary.step1_badge,
            &self.github.step1_card,
            &self.github.step1_num,
            &self.github.step1_badge,
            &self.github.pill_step1,
            "① ログイン",
        );
        apply_step_visuals(
            "2",
            summary.step2_state,
            &summary.step2_badge,
            &self.github.step2_card,
            &self.github.step2_num,
            &self.github.step2_badge,
            &self.github.pill_step2,
            "② リポジトリ",
        );
        apply_step_visuals(
            "3",
            summary.step3_state,
            &summary.step3_badge,
            &self.github.step3_card,
            &self.github.step3_num,
            &self.github.step3_badge,
            &self.github.pill_step3,
            "③ バックアップ開始",
        );

        let (watch_val, watch_sub) = watcher_state_labels(watcher);
        if let Some(ref e) = *env_ref {
            self.github.env_git_label.set_text(if e.git_available {
                &e.git_version
            } else {
                "見つかりません（git が必要です）"
            });
            let gh_txt = if e.gh_authenticated {
                let proto = if e.gh_protocol.is_empty() {
                    "https"
                } else {
                    &e.gh_protocol
                };
                format!("ログイン済み (@{} · {proto})", e.gh_user)
            } else if e.gh_available {
                "未ログイン（「GitHub にログイン…」から認証）".into()
            } else {
                "gh コマンドが見つかりません".into()
            };
            self.github.env_gh_label.set_text(&gh_txt);
            self.github
                .env_watcher_label
                .set_text(&format!("{watch_val} ({watch_sub})"));
        } else {
            self.github.env_git_label.set_text("確認中…");
            self.github.env_gh_label.set_text("確認中…");
            self.github
                .env_watcher_label
                .set_text(&format!("{watch_val} ({watch_sub})"));
        }

        self.github.metric_files_val.set_text(
            &if st.total_files == 0 && st.last_attempt_at.is_empty() {
                "—".to_string()
            } else {
                format!("{} 件", st.total_files)
            },
        );
        self.github.metric_files_sub.set_text(
            &if st.redacted_files > 0 {
                format!("伏せ字 {} 件", st.redacted_files)
            } else if st.total_files > 0 {
                "秘密情報検査 OK".into()
            } else {
                "初回同期待ち".into()
            },
        );
        self.github
            .metric_pending_val
            .set_text(&format!("{} 件", st.pending_commits));
        self.github.metric_pending_sub.set_text(
            if st.pending_commits > 0 {
                "再試行・手動送信待ち"
            } else {
                "未送信なし"
            },
        );
        self.github
            .metric_last_val
            .set_text(&format_sync_time_local(&st.last_success_at));
        self.github.metric_last_sub.set_text(
            &if st.last_commit.is_empty() {
                "コミットなし".to_string()
            } else {
                let sha: String = st.last_commit.chars().take(8).collect();
                format!("コミット {sha}")
            },
        );
        self.github.metric_watch_val.set_text(watch_val);
        self.github.metric_watch_sub.set_text(watch_sub);

        let log_sub = if !st.last_error.is_empty() {
            format!("直近エラー: {}", st.last_error)
        } else if !st.last_attempt_at.is_empty() {
            format!(
                "最終結果: {} ({})",
                st.last_status,
                format_sync_time_local(&st.last_attempt_at)
            )
        } else {
            "直近のバックアップ結果やエラー詳細を確認します".to_string()
        };
        self.github.log_sub_label.set_text(&log_sub);
    }

    fn collect_github_config_from_ui(&self) -> GitHubBackupConfig {
        let branch_raw = self.github.branch_entry.text().trim().to_string();
        GitHubBackupConfig {
            enabled: self.github.enabled_switch.is_active(),
            repo: self.github.repo_entry.text().trim().to_string(),
            branch: if branch_raw.is_empty() {
                "main".into()
            } else {
                branch_raw
            },
            auto_backup: self.github.auto_switch.is_active(),
            include_shared_notes: self.github.chk_shared_notes.is_active(),
            include_history: self.github.chk_history.is_active(),
            include_trash: self.github.chk_trash.is_active(),
            include_config: self.github.chk_config.is_active(),
            include_claude_md: self.github.chk_claude.is_active(),
            include_codex_md: self.github.chk_codex.is_active(),
            include_antigravity_md: self.github.chk_antigravity.is_active(),
            tool_secret_policy: match self.github.secret_policy_dd.selected() {
                1 => ToolSecretPolicy::Abort,
                _ => ToolSecretPolicy::Redact,
            },
            watch_debounce_secs: self.github.debounce_secs.get().clamp(1, 60),
        }
    }

    fn set_github_busy(&self, busy: bool) {
        self.github.busy.set(busy);
        let sens = !busy;
        self.github.hero_sync_btn.set_sensitive(sens);
        self.github.login_btn.set_sensitive(sens);
        self.github.refresh_env_btn.set_sensitive(sens);
        self.github.create_private_btn.set_sensitive(sens);
        self.github.pick_repo_btn.set_sensitive(sens);
        self.github.save_and_sync_btn.set_sensitive(sens);
        self.github.save_only_btn.set_sensitive(sens);
        self.github.sync_now_btn.set_sensitive(sens);
        self.github.restore_btn.set_sensitive(sens);
        self.github.log_btn.set_sensitive(sens);
        if busy {
            self.github.hero_open_web_btn.set_sensitive(false);
            self.github.open_web_btn.set_sensitive(false);
            self.github.unlink_btn.set_sensitive(false);
        } else {
            self.github
                .unlink_btn
                .set_sensitive(self.store.paths().github_config().is_file());
        }
    }

    fn open_current_github_web(&self) {
        let typed = self.github.repo_entry.text();
        let env_url = self
            .last_gh_env
            .borrow()
            .as_ref()
            .and_then(|e| e.repo_web_url.clone());
        let url = crate::github::repo_web_url(typed.trim()).or(env_url);
        let Some(u) = url else {
            self.toast("GitHub リポジトリ URL を特定できません（ローカルパスまたは未入力です）");
            return;
        };
        if let Err(e) = open_github_url(&u) {
            self.show_error("ブラウザ起動エラー", &e);
        }
    }

    fn run_github_env_refresh_async(self: &Rc<Self>, show_toast: bool) {
        if self.github.busy.get() {
            if show_toast {
                self.toast("GitHub 処理を実行中です");
            }
            return;
        }
        let cfg = self.collect_github_config_from_ui();
        self.set_github_busy(true);
        let store = self.store.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let env = store.get_github_env(Some(&cfg));
            let watcher = store.get_github_watcher_state();
            let _ = tx.send((env, watcher));
        });

        let s = self.clone();
        glib::timeout_add_local(Duration::from_millis(60), move || match rx.try_recv() {
            Ok((env, watcher)) => {
                *s.last_gh_env.borrow_mut() = Some(env.clone());
                s.last_gh_watcher.set(watcher);
                s.github.env_loaded.set(true);
                s.set_github_busy(false);
                s.load_github_backup_ui();
                if show_toast {
                    if !env.git_available {
                        s.toast("git コマンドが見つかりません");
                    } else if env.gh_authenticated {
                        s.toast(&format!(
                            "GitHub 接続を確認しました (@{})",
                            env.gh_user
                        ));
                    } else {
                        s.toast("GitHub に未ログインです。ステップ 1 の「GitHub にログイン…」を押してください");
                    }
                }
                glib::ControlFlow::Break
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                s.set_github_busy(false);
                s.load_github_backup_ui();
                glib::ControlFlow::Break
            }
        });
    }

    fn open_github_login_dialog(self: &Rc<Self>) {
        let dlg = adw::AlertDialog::new(
            Some("GitHub にログイン (gh CLI)"),
            Some(
                "1. 下の「端末を開いてログイン開始」を押すと Ringo Terminal が開き、GitHub 認証が開始されます。\n\
                 2. 画面の案内どおりブラウザでコードを入力して承認してください（コードは自動でクリップボードにコピーされます）。\n\
                 3. 完了後にこの画面へ戻り、「接続状態を再確認」を押すと次のステップへ進めます。",
            ),
        );
        dlg.add_response("cancel", "閉じる");
        dlg.add_response("copy", "コマンドをコピー");
        dlg.add_response("launch", "端末を開いてログイン開始");
        dlg.set_response_appearance("launch", adw::ResponseAppearance::Suggested);
        dlg.set_default_response(Some("launch"));

        let s = self.clone();
        dlg.connect_response(None, move |_, resp| match resp {
            "copy" => {
                if copy_text_to_clipboard("gh auth login --hostname github.com --web --clipboard") {
                    s.toast("ログインコマンドをクリップボードにコピーしました");
                }
            }
            "launch" => match launch_gh_login_terminal() {
                Ok(()) => s.toast(
                    "端末で GitHub ログインを開始しました。完了後に「接続状態を再確認」を押してください",
                ),
                Err(e) => s.show_error("端末起動エラー", &e),
            },
            _ => {}
        });
        dlg.present(Some(&self.window));
    }

    fn save_github_settings_from_ui(self: &Rc<Self>) {
        let cfg = self.collect_github_config_from_ui();
        match self.store.save_github_config(&cfg) {
            Ok(saved) => {
                self.load_github_backup_ui();
                self.toast(if saved.enabled {
                    "GitHub バックアップ設定を保存しました"
                } else {
                    "GitHub バックアップ設定を保存しました（現在一時停止中）"
                });
                if !self.smoke_test && !self.github.busy.get() && !saved.repo.trim().is_empty() {
                    self.run_github_env_refresh_async(false);
                }
            }
            Err(e) => self.show_error("GitHub 設定エラー", &e.to_string()),
        }
    }

    fn run_github_sync_async(self: &Rc<Self>, save_ui_first: bool) {
        if self.github.busy.get() {
            self.toast("GitHub バックアップを実行中です");
            return;
        }
        if save_ui_first {
            let mut ui_cfg = self.collect_github_config_from_ui();
            if ui_cfg.repo.trim().is_empty() {
                self.show_error(
                    "バックアップ先が未設定です",
                    "先にステップ 2 で「専用 Private リポジトリを作成して連携…」または既存リポジトリを選択してください。",
                );
                return;
            }
            if !ui_cfg.enabled {
                ui_cfg.enabled = true;
            }
            if let Err(e) = self.store.save_github_config(&ui_cfg) {
                self.show_error("GitHub 設定エラー", &e.to_string());
                return;
            }
        } else {
            match self.store.get_github_config() {
                Ok(c) if c.enabled && !c.repo.is_empty() => {}
                Ok(_) => {
                    self.toast("GitHub バックアップが未設定または無効です");
                    return;
                }
                Err(e) => {
                    self.show_error("GitHub 設定エラー", &e.to_string());
                    return;
                }
            }
        }

        self.set_github_busy(true);
        self.github
            .hero_subtitle
            .set_text("GitHub へ記憶をバックアップしています…");
        let store = self.store.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let res = store.sync_github_now(true, "gui", "GUI から手動バックアップ");
            let env = store.get_github_env(None);
            let watcher = store.get_github_watcher_state();
            let _ = tx.send((res, env, watcher));
        });

        let s = self.clone();
        glib::timeout_add_local(Duration::from_millis(60), move || {
            match rx.try_recv() {
                Ok((res, env, watcher)) => {
                    *s.last_gh_env.borrow_mut() = Some(env);
                    s.last_gh_watcher.set(watcher);
                    s.github.env_loaded.set(true);
                    s.set_github_busy(false);
                    s.load_github_backup_ui();
                    match res {
                        Ok(rep) => {
                            if rep.committed && rep.pushed {
                                let red = if rep.redacted_files > 0 {
                                    format!("・伏せ字 {} 件", rep.redacted_files)
                                } else {
                                    String::new()
                                };
                                s.toast(&format!(
                                    "GitHub へバックアップしました（対象 {} 件・変更 {} 件{red}）",
                                    rep.counts.total_files, rep.changed_files
                                ));
                            } else if rep.pushed {
                                s.toast("未送信のバックアップを GitHub へ送信しました");
                            } else {
                                s.toast("GitHub バックアップは最新です（変更なし）");
                            }
                        }
                        Err(e) => s.show_error("GitHub バックアップエラー", &e.to_string()),
                    }
                    glib::ControlFlow::Break
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    s.set_github_busy(false);
                    s.load_github_backup_ui();
                    glib::ControlFlow::Break
                }
            }
        });
    }

    fn open_create_private_repo_dialog(self: &Rc<Self>) {
        if self.github.busy.get() {
            self.toast("GitHub 処理を実行中です");
            return;
        }
        let dlg = adw::AlertDialog::new(
            Some("専用 Private リポジトリを新規作成"),
            Some("GitHub CLI (gh) を使って非公開 (Private) リポジトリを作成し、そのまま自動バックアップを開始します。"),
        );
        let bx = make_box(true, 8, "");
        let name_e = make_form_entry("agent-memory-backup");
        name_e.set_text("agent-memory-backup");
        let desc_e = make_form_entry("AI shared memory automatic backup (agent-memory)");
        desc_e.set_text("AI shared memory automatic backup (agent-memory)");
        bx.append(&make_field_label_left("リポジトリ名:"));
        bx.append(&name_e);
        bx.append(&make_field_label_left("説明 (任意):"));
        bx.append(&desc_e);
        dlg.set_extra_child(Some(&bx));

        dlg.add_response("cancel", "キャンセル");
        dlg.add_response("create", "Private リポジトリを作成");
        dlg.set_response_appearance("create", adw::ResponseAppearance::Suggested);
        dlg.set_default_response(Some("create"));

        let s = self.clone();
        dlg.connect_response(None, move |_, resp| {
            if resp != "create" {
                return;
            }
            let rname = name_e.text().trim().to_string();
            let rdesc = desc_e.text().trim().to_string();
            if rname.is_empty() {
                s.show_error("入力エラー", "リポジトリ名を入力してください。");
                return;
            }
            s.set_github_busy(true);
            s.github
                .hero_subtitle
                .set_text("Private リポジトリを作成しています…");
            let store = s.store.clone();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let res = store.create_private_github_repo(&rname, &rdesc);
                let _ = tx.send(res);
            });

            let s2 = s.clone();
            glib::timeout_add_local(Duration::from_millis(60), move || {
                match rx.try_recv() {
                    Ok(res) => {
                        s2.set_github_busy(false);
                        match res {
                            Ok((nwo, _url)) => {
                                s2.github.repo_entry.set_text(&nwo);
                                s2.github.enabled_switch.set_active(true);
                                s2.github.auto_switch.set_active(true);
                                let cfg = s2.collect_github_config_from_ui();
                                match s2.store.save_github_config(&cfg) {
                                    Ok(_) => {
                                        s2.load_github_backup_ui();
                                        s2.toast(&format!(
                                            "Private リポジトリを作成しました: {nwo}。初回バックアップを開始します…"
                                        ));
                                        s2.run_github_sync_async(false);
                                    }
                                    Err(e) => s2.show_error("設定保存エラー", &e.to_string()),
                                }
                            }
                            Err(e) => {
                                s2.load_github_backup_ui();
                                s2.show_error("リポジトリ作成エラー", &e.to_string());
                            }
                        }
                        glib::ControlFlow::Break
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        s2.set_github_busy(false);
                        s2.load_github_backup_ui();
                        glib::ControlFlow::Break
                    }
                }
            });
        });
        dlg.present(Some(&self.window));
    }

    fn open_pick_existing_repo_dialog(self: &Rc<Self>) {
        if self.github.busy.get() {
            self.toast("GitHub 処理を実行中です");
            return;
        }
        self.set_github_busy(true);
        self.github
            .hero_subtitle
            .set_text("GitHub から既存リポジトリ一覧を取得しています…");
        let store = self.store.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let res = store.list_github_repos(50);
            let _ = tx.send(res);
        });

        let s = self.clone();
        glib::timeout_add_local(Duration::from_millis(60), move || match rx.try_recv() {
            Ok(res) => {
                s.set_github_busy(false);
                s.load_github_backup_ui();
                match res {
                    Ok(repos) if repos.is_empty() => {
                        s.toast(
                            "既存リポジトリが見つかりません。「専用 Private リポジトリを作成して連携…」をご利用ください",
                        );
                    }
                    Ok(repos) => {
                        s.present_repo_picker_dialog(repos);
                    }
                    Err(e) => s.show_error("リポジトリ一覧取得エラー", &e.to_string()),
                }
                glib::ControlFlow::Break
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                s.set_github_busy(false);
                s.load_github_backup_ui();
                glib::ControlFlow::Break
            }
        });
    }

    fn present_repo_picker_dialog(self: &Rc<Self>, repos: Vec<GitHubRepoItem>) {
        let dlg = adw::AlertDialog::new(
            Some("既存の GitHub リポジトリを選択"),
            Some("バックアップ先に使うリポジトリを選んでください（Private リポジトリを強く推奨します）。"),
        );

        let sc = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .min_content_height(260)
            .max_content_height(360)
            .build();
        sc.set_size_request(500, 280);

        let lb = gtk::ListBox::new();
        lb.set_selection_mode(gtk::SelectionMode::Single);
        lb.add_css_class("mm-gh-repo-list");

        let current_repo = self.github.repo_entry.text().trim().to_string();
        let mut selected_idx = 0i32;

        for (idx, item) in repos.iter().enumerate() {
            if !current_repo.is_empty()
                && (item.name_with_owner == current_repo || item.url == current_repo)
            {
                selected_idx = idx as i32;
            }
            let row = gtk::ListBoxRow::new();
            row.add_css_class("mm-gh-repo-row");
            let bx = make_box(true, 4, "");
            let top = make_box(false, 8, "");
            let name_lbl = make_label(&item.name_with_owner, "mm-row-title", false, false, true);
            name_lbl.set_hexpand(true);
            top.append(&name_lbl);

            let badge = make_label(
                if item.is_private {
                    "Private (推奨)"
                } else {
                    "Public (注意)"
                },
                if item.is_private {
                    "mm-badge shared"
                } else {
                    "mm-badge warn"
                },
                false,
                false,
                false,
            );
            top.append(&badge);
            let br_lbl = make_label(&item.default_branch, "mm-muted mm-mono", false, false, false);
            top.append(&br_lbl);
            bx.append(&top);

            if !item.description.is_empty() {
                let desc_lbl = make_label(&item.description, "mm-muted", false, false, true);
                bx.append(&desc_lbl);
            }
            row.set_child(Some(&bx));
            lb.append(&row);
        }

        if let Some(row) = lb.row_at_index(selected_idx) {
            lb.select_row(Some(&row));
        }
        sc.set_child(Some(&lb));
        dlg.set_extra_child(Some(&sc));

        dlg.add_response("cancel", "キャンセル");
        dlg.add_response("select", "このリポジトリを選択");
        dlg.set_response_appearance("select", adw::ResponseAppearance::Suggested);
        dlg.set_default_response(Some("select"));

        let s = self.clone();
        dlg.connect_response(None, move |_, resp| {
            if resp != "select" {
                return;
            }
            let Some(row) = lb.selected_row() else {
                return;
            };
            let idx = row.index();
            if idx < 0 {
                return;
            }
            if let Some(item) = repos.get(idx as usize) {
                s.github.repo_entry.set_text(&item.name_with_owner);
                s.github.branch_entry.set_text(&item.default_branch);
                s.github.enabled_switch.set_active(true);
                if item.is_private {
                    s.toast(&format!(
                        "リポジトリを設定しました: {}。ステップ 3 のボタンでバックアップを開始できます",
                        item.name_with_owner
                    ));
                } else {
                    s.toast(&format!(
                        "注意: {} は公開リポジトリです（Private リポジトリ推奨）",
                        item.name_with_owner
                    ));
                }
                s.run_github_env_refresh_async(false);
            }
        });
        dlg.present(Some(&self.window));
    }

    fn open_github_restore_dialog(self: &Rc<Self>) {
        if self.github.busy.get() {
            self.toast("GitHub 処理を実行中です");
            return;
        }
        let cfg = self.collect_github_config_from_ui();
        if cfg.repo.is_empty() {
            self.show_error(
                "復元エラー",
                "先にステップ 2 で復元元のリポジトリを指定してください。",
            );
            return;
        }
        if let Err(e) = self.store.save_github_config(&cfg) {
            self.show_error("設定エラー", &e.to_string());
            return;
        }

        self.set_github_busy(true);
        self.github
            .hero_subtitle
            .set_text("GitHub のバックアップ内容を確認しています…");
        let store = self.store.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let res = store.restore_from_github(&RestoreOptions {
                dry_run: true,
                reindex: false,
                ..Default::default()
            });
            let _ = tx.send(res);
        });

        let s = self.clone();
        glib::timeout_add_local(Duration::from_millis(60), move || {
            match rx.try_recv() {
                Ok(res) => {
                    s.set_github_busy(false);
                    s.load_github_backup_ui();
                    let preview = match res {
                        Ok(p) => p,
                        Err(e) => {
                            s.show_error("GitHub 確認エラー", &e.to_string());
                            return glib::ControlFlow::Break;
                        }
                    };
                    let sha_disp = preview.commit_sha.as_deref().unwrap_or("—");
                    let body = format!(
                        "対象リビジョン: {sha_disp}\n\n\
                         共有ノート: 新規 {} / 競合 {} / 同一 {}\n\
                         変更履歴:   新規 {} / 競合 {}\n\
                         ゴミ箱:     新規 {} / 競合 {}\n\
                         Claude MD:  新規 {} / 競合 {}\n\
                         Codex MD:   新規 {} / 競合 {}\n\
                         Antigravity: 新規 {} / 競合 {}",
                        preview.shared_notes.added,
                        preview.shared_notes.skipped,
                        preview.shared_notes.unchanged,
                        preview.history.added,
                        preview.history.skipped,
                        preview.trash.added,
                        preview.trash.skipped,
                        preview.claude.added,
                        preview.claude.skipped,
                        preview.codex.added,
                        preview.codex.skipped,
                        preview.antigravity.added,
                        preview.antigravity.skipped,
                    );

                    let dlg = adw::AlertDialog::new(Some("GitHub バックアップから復元"), Some(&body));
                    let bx = make_box(true, 6, "");

                    let c_notes = gtk::CheckButton::with_label("共有ノート (notes/)");
                    c_notes.set_active(true);
                    let c_hist = gtk::CheckButton::with_label("変更履歴 (history/)");
                    c_hist.set_active(true);
                    let c_trash = gtk::CheckButton::with_label("ゴミ箱 (trash/)");
                    c_trash.set_active(true);
                    let c_cfg = gtk::CheckButton::with_label("除外設定 (config.json)");
                    c_cfg.set_active(false);
                    let c_claude = gtk::CheckButton::with_label("Claude Code MD");
                    c_claude.set_active(true);
                    let c_codex = gtk::CheckButton::with_label("Codex MD");
                    c_codex.set_active(true);
                    let c_agy = gtk::CheckButton::with_label("Antigravity MD");
                    c_agy.set_active(true);

                    let conflict_dd = gtk::DropDown::from_strings(&[
                        "既存ファイルをスキップ（安全・既定）",
                        "既存ファイルを上書き（退避あり）",
                        "別名で復元（-restored を付与）",
                    ]);
                    conflict_dd.add_css_class("mm-filter-dd");

                    for w in [
                        &c_notes, &c_hist, &c_trash, &c_cfg, &c_claude, &c_codex, &c_agy,
                    ] {
                        bx.append(w);
                    }
                    bx.append(&make_field_label_left("重複時の処理:"));
                    bx.append(&conflict_dd);
                    dlg.set_extra_child(Some(&bx));

                    dlg.add_response("cancel", "キャンセル");
                    dlg.add_response("restore", "復元を実行");
                    dlg.set_response_appearance("restore", adw::ResponseAppearance::Suggested);
                    dlg.set_default_response(Some("restore"));

                    let s2 = s.clone();
                    dlg.connect_response(None, move |_, resp| {
                        if resp != "restore" {
                            return;
                        }
                        let conflict = match conflict_dd.selected() {
                            1 => ConflictPolicy::Overwrite,
                            2 => ConflictPolicy::Rename,
                            _ => ConflictPolicy::Skip,
                        };
                        let opts = RestoreOptions {
                            include_shared_notes: c_notes.is_active(),
                            include_history: c_hist.is_active(),
                            include_trash: c_trash.is_active(),
                            include_config: c_cfg.is_active(),
                            include_claude_md: c_claude.is_active(),
                            include_codex_md: c_codex.is_active(),
                            include_antigravity_md: c_agy.is_active(),
                            conflict,
                            dry_run: false,
                            reindex: true,
                        };
                        s2.set_github_busy(true);
                        let store2 = s2.store.clone();
                        let (tx2, rx2) = std::sync::mpsc::channel();
                        std::thread::spawn(move || {
                            let r = store2.restore_from_github(&opts);
                            let _ = tx2.send(r);
                        });
                        let s3 = s2.clone();
                        glib::timeout_add_local(Duration::from_millis(60), move || {
                            match rx2.try_recv() {
                                Ok(r) => {
                                    s3.set_github_busy(false);
                                    s3.load_github_backup_ui();
                                    match r {
                                        Ok(rep) => {
                                            s3.toast(&format!(
                                                "GitHub から復元完了: 共有ノート +{} / 上書き {} / 別名 {} / ツールMD +{}",
                                                rep.shared_notes.added,
                                                rep.shared_notes.overwritten,
                                                rep.shared_notes.renamed,
                                                rep.claude.added + rep.codex.added + rep.antigravity.added
                                            ));
                                            s3.graph.dirty.set(true);
                                            s3.load_config_and_backups();
                                            if let Ok(stats) = s3.store.get_overview_stats(false) {
                                                s3.update_sidebar_counts(&stats);
                                            }
                                        }
                                        Err(e) => s3.show_error("GitHub 復元エラー", &e.to_string()),
                                    }
                                    glib::ControlFlow::Break
                                }
                                Err(std::sync::mpsc::TryRecvError::Empty) => {
                                    glib::ControlFlow::Continue
                                }
                                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                                    s3.set_github_busy(false);
                                    s3.load_github_backup_ui();
                                    glib::ControlFlow::Break
                                }
                            }
                        });
                    });
                    dlg.present(Some(&s.window));
                    glib::ControlFlow::Break
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    s.set_github_busy(false);
                    s.load_github_backup_ui();
                    glib::ControlFlow::Break
                }
            }
        });
    }

    fn open_github_log_dialog(&self) {
        let lines = self.store.get_github_log(120);
        let text = if lines.is_empty() {
            "GitHub バックアップのログはまだありません。".to_string()
        } else {
            lines.join("\n")
        };
        let dlg = adw::AlertDialog::new(Some("GitHub バックアップログ"), None);
        let (sc, tv) = make_doc_editor(false, 260, false);
        sc.set_size_request(540, 260);
        set_textview_text(&tv, &text);
        dlg.set_extra_child(Some(&sc));
        dlg.add_response("close", "閉じる");
        dlg.set_default_response(Some("close"));
        dlg.present(Some(&self.window));
    }

    fn open_github_unlink_dialog(self: &Rc<Self>) {
        if self.github.busy.get() {
            self.toast("GitHub 処理を実行中です");
            return;
        }
        let dlg = adw::AlertDialog::new(
            Some("GitHub 連携を解除しますか？"),
            Some(
                "この PC の連携設定 (github-backup.json) を削除し、自動バックアップを停止します。\n\n\
                 ローカルの記憶ファイルと、GitHub 上のリポジトリおよびこれまでの履歴はそのまま残ります。",
            ),
        );
        dlg.add_response("cancel", "キャンセル");
        dlg.add_response("unlink", "連携を解除");
        dlg.set_response_appearance("unlink", adw::ResponseAppearance::Destructive);
        dlg.set_default_response(Some("cancel"));

        let s = self.clone();
        dlg.connect_response(None, move |_, resp| {
            if resp != "unlink" {
                return;
            }
            match s.store.remove_github_config() {
                Ok(()) => {
                    *s.last_gh_env.borrow_mut() = None;
                    s.github.env_loaded.set(false);
                    s.load_github_backup_ui();
                    s.toast("GitHub 連携を解除しました（記憶データとリモートは保持されています）");
                    if !s.smoke_test {
                        s.run_github_env_refresh_async(false);
                    }
                }
                Err(e) => s.show_error("解除エラー", &e.to_string()),
            }
        });
        dlg.present(Some(&self.window));
    }

    // ---- Storage & Agent Import Page ----
    fn load_storage_page(self: &Rc<Self>) {
        let info = self.store.get_storage_info();
        self.storage
            .current_dir_label
            .set_text(&info.current_data_dir);
        for cls in ["shared", "warn"] {
            self.storage.status_badge.remove_css_class(cls);
        }
        if info.overridden_by_env {
            self.storage.status_badge.set_text("環境変数で上書き");
            self.storage.status_badge.add_css_class("warn");
        } else if info.is_custom {
            self.storage.status_badge.set_text("カスタム保存先");
            self.storage.status_badge.add_css_class("shared");
        } else {
            self.storage.status_badge.set_text("既定");
        }
        self.storage.env_override_label.set_visible(info.overridden_by_env);
        self.storage.reset_dir_btn.set_sensitive(info.is_custom);
        self.storage.counts_label.set_text(&format!(
            "共有ノート {} 件 · 変更履歴 {} 件 · ゴミ箱 {} 件 · バックアップ {} 件",
            info.counts.notes, info.counts.history, info.counts.trash, info.counts.backups
        ));
        self.storage.cache_caption_label.set_text(&format!(
            "検索索引 (index.sqlite) と自動想起ログは SQLite WAL 破損を防ぐためローカルキャッシュ ({}) に保持されます。",
            info.cache_dir
        ));
        self.storage.config_caption_label.set_text(&format!(
            "保存先設定ファイル ({}) は Claude Code・Codex・OpenCode・Antigravity・ウィジェットへ共通反映されます。",
            info.storage_config_path
        ));

        if let Ok(stats) = self.store.get_overview_stats(false) {
            let claude_n = stats.by_source.get("claude").copied().unwrap_or(0);
            let codex_n = stats.by_source.get("codex").copied().unwrap_or(0);
            let oc_n = stats.by_source.get("opencode").copied().unwrap_or(0);
            let agy_n = stats.by_source.get("antigravity").copied().unwrap_or(0);
            let ext_n = stats.by_source.get("external").copied().unwrap_or(0);
            self.storage.import_summary_label.set_text(&format!(
                "現在索引されている記憶: Claude {claude_n} / Codex {codex_n} / OpenCode {oc_n} / Antigravity {agy_n} / 外部 {ext_n} 件。選択した項目を共有ノートへ取り込めます。"
            ));
        }

        clear_box(&self.storage.custom_sources_box);
        let customs = self.store.list_custom_sources();
        if customs.is_empty() {
            let row = make_box(false, 10, "mm-settings-row");
            let left = make_box(true, 2, "");
            left.set_hexpand(true);
            left.append(&make_label(
                "登録済みの外部・カスタム記憶ディレクトリはありません",
                "mm-settings-row-title",
                false,
                false,
                true,
            ));
            left.append(&make_label(
                "「ディレクトリを追加…」から他 PC のエージェントバックアップやプロジェクトの Markdown / ルールフォルダを追加できます。",
                "mm-muted",
                true,
                false,
                false,
            ));
            row.append(&left);
            self.storage.custom_sources_box.append(&row);
            return;
        }

        for item in customs {
            let row = make_box(false, 10, "mm-settings-row");
            let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            dot.add_css_class("mm-dot");
            dot.add_css_class(&item.effective_source);
            dot.set_valign(gtk::Align::Center);
            row.append(&dot);

            let left = make_box(true, 3, "");
            left.set_hexpand(true);
            left.set_valign(gtk::Align::Center);

            let top = make_box(false, 6, "");
            top.append(&make_label(
                &item.config.label,
                "mm-settings-row-title",
                false,
                false,
                true,
            ));
            top.append(&make_label(
                item.config.format.label_ja(),
                "mm-badge",
                false,
                false,
                false,
            ));
            if item.exists {
                top.append(&make_label(
                    &item.detected_summary,
                    &format!("mm-badge {}", item.effective_source),
                    false,
                    false,
                    true,
                ));
            } else {
                top.append(&make_label(
                    "ディレクトリ不在",
                    "mm-badge warn",
                    false,
                    false,
                    false,
                ));
            }
            left.append(&top);

            let path_line = if item.config.project.is_empty() {
                item.config.path.clone()
            } else {
                format!("{}  (project: {})", item.config.path, item.config.project)
            };
            left.append(&make_label(&path_line, "mm-muted mm-mono", true, true, false));
            row.append(&left);

            let sw = gtk::Switch::builder()
                .active(item.config.enabled)
                .valign(gtk::Align::Center)
                .tooltip_text("検索索引への読み込みを有効/無効にする")
                .build();
            {
                let s = self.clone();
                let sid = item.config.id.clone();
                let lbl = item.config.label.clone();
                sw.connect_state_set(move |_, active| {
                    match s.store.set_custom_source_enabled(&sid, active) {
                        Ok(_) => {
                            s.graph.dirty.set(true);
                            s.toast(&format!(
                                "「{lbl}」を{}しました",
                                if active { "有効化" } else { "無効化" }
                            ));
                            if let Ok(stats) = s.store.get_overview_stats(false) {
                                s.update_sidebar_counts(&stats);
                            }
                        }
                        Err(e) => s.show_error("更新エラー", &e.to_string()),
                    }
                    glib::Propagation::Proceed
                });
            }
            row.append(&sw);

            let imp_btn = gtk::Button::with_label("取込…");
            imp_btn.set_tooltip_text(Some("このディレクトリの記憶を共有ノートへ取り込む"));
            imp_btn.add_css_class("mm-action");
            imp_btn.set_valign(gtk::Align::Center);
            imp_btn.set_sensitive(item.exists);
            {
                let s = self.clone();
                let p = PathBuf::from(&item.config.path);
                imp_btn.connect_clicked(move |_| {
                    s.open_agent_import_dialog(Some(p.clone()));
                });
            }
            row.append(&imp_btn);

            let del_btn = gtk::Button::with_label("削除");
            del_btn.set_tooltip_text(Some("このディレクトリの登録を解除（元ファイルは削除しません）"));
            del_btn.add_css_class("mm-danger");
            del_btn.set_valign(gtk::Align::Center);
            {
                let s = self.clone();
                let sid = item.config.id.clone();
                let lbl = item.config.label.clone();
                del_btn.connect_clicked(move |_| {
                    let dlg = adw::AlertDialog::new(
                        Some(&format!("「{lbl}」の登録を解除しますか？")),
                        Some("索引から除外されます。フォルダ内の元ファイル自体は削除されません。"),
                    );
                    dlg.add_response("cancel", "キャンセル");
                    dlg.add_response("remove", "登録を解除");
                    dlg.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
                    dlg.set_default_response(Some("cancel"));
                    let s2 = s.clone();
                    let sid2 = sid.clone();
                    let lbl2 = lbl.clone();
                    dlg.connect_response(None, move |_, resp| {
                        if resp != "remove" {
                            return;
                        }
                        match s2.store.remove_custom_source(&sid2) {
                            Ok(_) => {
                                s2.toast(&format!("「{lbl2}」の登録を解除しました"));
                                s2.graph.dirty.set(true);
                                s2.load_storage_page();
                                if let Ok(stats) = s2.store.get_overview_stats(false) {
                                    s2.update_sidebar_counts(&stats);
                                }
                            }
                            Err(e) => s2.show_error("削除エラー", &e.to_string()),
                        }
                    });
                    dlg.present(Some(&s.window));
                });
            }
            row.append(&del_btn);

            self.storage.custom_sources_box.append(&row);
        }
    }

    fn open_change_data_dir_dialog(self: &Rc<Self>) {
        let chooser = gtk::FileDialog::builder()
            .title("新しい共有記憶の保存先ディレクトリを選択")
            .build();
        let cur_dir = self.store.paths().data;
        if cur_dir.is_dir() {
            chooser.set_initial_folder(Some(&gtk::gio::File::for_path(&cur_dir)));
        }
        let s = self.clone();
        chooser.select_folder(
            Some(&self.window),
            None::<&gtk::gio::Cancellable>,
            move |res| {
                let Ok(file) = res else { return };
                let Some(target) = file.path() else {
                    s.show_error("選択エラー", "ローカルのディレクトリを選択してください。");
                    return;
                };
                let insp = match s.store.inspect_target_data_dir(&target) {
                    Ok(i) => i,
                    Err(e) => {
                        s.show_error("保存先エラー", &e.to_string());
                        return;
                    }
                };
                let body = format!(
                    "現在: {}\n変更先: {}\n\n\
                     現在のデータ: ノート {} / 履歴 {} / ゴミ箱 {} / バックアップ {}\n\
                     変更先既存:   ノート {} / 履歴 {} / ゴミ箱 {} / バックアップ {}{}",
                    insp.source_dir,
                    insp.target_dir,
                    insp.source_counts.notes,
                    insp.source_counts.history,
                    insp.source_counts.trash,
                    insp.source_counts.backups,
                    insp.target_counts.notes,
                    insp.target_counts.history,
                    insp.target_counts.trash,
                    insp.target_counts.backups,
                    if insp.conflicting_files > 0 {
                        format!("\n\n※ 同名で内容の異なるファイルが {} 件あります。", insp.conflicting_files)
                    } else {
                        String::new()
                    }
                );
                let dlg = adw::AlertDialog::new(
                    Some("共有記憶の保存先ディレクトリを変更しますか？"),
                    Some(&body),
                );
                let bx = make_box(true, 8, "");
                bx.append(&make_field_label_left("データの移行方法:"));
                let mode_dd = gtk::DropDown::from_strings(&[
                    "移動する（元フォルダから変更先へ移動・推奨）",
                    "コピーする（元フォルダにも複製を残す）",
                    "切替のみ（ファイル移行せず変更先の既存データを使用）",
                ]);
                mode_dd.add_css_class("mm-filter-dd");
                mode_dd.set_selected(match insp.recommended_mode {
                    StorageMigrationMode::Move => 0,
                    StorageMigrationMode::Copy => 1,
                    StorageMigrationMode::SwitchOnly => 2,
                });
                bx.append(&mode_dd);

                let overwrite_chk = gtk::CheckButton::with_label(
                    "変更先にある同名ファイルを現在の内容で上書きする",
                );
                overwrite_chk.set_active(false);
                overwrite_chk.set_visible(insp.conflicting_files > 0);
                bx.append(&overwrite_chk);

                dlg.set_extra_child(Some(&bx));
                dlg.add_response("cancel", "キャンセル");
                dlg.add_response("apply", "変更を実行");
                dlg.set_response_appearance("apply", adw::ResponseAppearance::Suggested);
                dlg.set_default_response(Some("apply"));

                let s2 = s.clone();
                let target2 = target.clone();
                dlg.connect_response(None, move |_, resp| {
                    if resp != "apply" {
                        return;
                    }
                    let mode = match mode_dd.selected() {
                        1 => StorageMigrationMode::Copy,
                        2 => StorageMigrationMode::SwitchOnly,
                        _ => StorageMigrationMode::Move,
                    };
                    let overwrite = overwrite_chk.is_visible() && overwrite_chk.is_active();
                    s2.run_change_data_dir_async(Some(target2.clone()), mode, overwrite);
                });
                dlg.present(Some(&s.window));
            },
        );
    }

    fn open_reset_data_dir_dialog(self: &Rc<Self>) {
        let info = self.store.get_storage_info();
        if !info.is_custom {
            self.toast("すでに既定のディレクトリを使用しています");
            return;
        }
        let body = format!(
            "現在: {}\n既定: {}\n\n共有記憶の保存先を既定のディレクトリに戻します。",
            info.current_data_dir, info.default_data_dir
        );
        let dlg = adw::AlertDialog::new(Some("保存先を既定ディレクトリに戻しますか？"), Some(&body));
        let bx = make_box(true, 8, "");
        bx.append(&make_field_label_left("データの移行方法:"));
        let mode_dd = gtk::DropDown::from_strings(&[
            "移動する（現在のフォルダから既定へ移動）",
            "コピーする（現在のフォルダにも残す）",
            "切替のみ（ファイルは移動せず設定だけ戻す）",
        ]);
        mode_dd.add_css_class("mm-filter-dd");
        bx.append(&mode_dd);
        let overwrite_chk = gtk::CheckButton::with_label("既定側の同名ファイルを上書きする");
        bx.append(&overwrite_chk);
        dlg.set_extra_child(Some(&bx));

        dlg.add_response("cancel", "キャンセル");
        dlg.add_response("reset", "既定に戻す");
        dlg.set_response_appearance("reset", adw::ResponseAppearance::Suggested);
        dlg.set_default_response(Some("reset"));

        let s = self.clone();
        dlg.connect_response(None, move |_, resp| {
            if resp != "reset" {
                return;
            }
            let mode = match mode_dd.selected() {
                1 => StorageMigrationMode::Copy,
                2 => StorageMigrationMode::SwitchOnly,
                _ => StorageMigrationMode::Move,
            };
            s.run_change_data_dir_async(None, mode, overwrite_chk.is_active());
        });
        dlg.present(Some(&self.window));
    }

    fn run_change_data_dir_async(
        self: &Rc<Self>,
        target: Option<PathBuf>,
        mode: StorageMigrationMode,
        overwrite_existing: bool,
    ) {
        self.storage.change_dir_btn.set_sensitive(false);
        self.storage.reset_dir_btn.set_sensitive(false);
        self.toast("保存先ディレクトリの変更と索引の再構築を実行しています…");

        let store = self.store.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let res = store.change_data_dir(target.as_deref(), mode, overwrite_existing);
            let _ = tx.send(res);
        });

        let s = self.clone();
        glib::timeout_add_local(Duration::from_millis(40), move || match rx.try_recv() {
            Ok(res) => {
                s.storage.change_dir_btn.set_sensitive(true);
                match res {
                    Ok(rep) => {
                        s.graph.dirty.set(true);
                        s.load_storage_page();
                        s.load_config_and_backups();
                        s.load_shared_notes();
                        if let Ok(stats) = s.store.get_overview_stats(false) {
                            s.update_sidebar_counts(&stats);
                        }
                        s.toast(&format!(
                            "保存先を変更しました: {}（移行 {} 件・スキップ {} 件）",
                            rep.new_data_dir, rep.migrated_files, rep.skipped_existing
                        ));
                    }
                    Err(e) => {
                        s.load_storage_page();
                        s.show_error("保存先変更エラー", &e.to_string());
                    }
                }
                glib::ControlFlow::Break
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                s.storage.change_dir_btn.set_sensitive(true);
                s.load_storage_page();
                glib::ControlFlow::Break
            }
        });
    }

    fn open_agent_import_dialog(self: &Rc<Self>, dir_opt: Option<PathBuf>) {
        self.storage.import_local_btn.set_sensitive(false);
        self.storage.import_dir_btn.set_sensitive(false);
        self.toast("AI 記憶をスキャンしています…");

        let store = self.store.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let res = match dir_opt {
                Some(ref dir) => store.scan_directory_agent_memories(dir, CustomSourceFormat::Auto),
                None => store.scan_local_agent_memories(),
            };
            let _ = tx.send(res);
        });

        let s = self.clone();
        glib::timeout_add_local(Duration::from_millis(40), move || match rx.try_recv() {
            Ok(res) => {
                s.storage.import_local_btn.set_sensitive(true);
                s.storage.import_dir_btn.set_sensitive(true);
                match res {
                    Ok(scan) if scan.candidates.is_empty() => {
                        s.toast(&format!(
                            "取り込み可能な記憶が見つかりませんでした（{}）",
                            scan.origin_label
                        ));
                    }
                    Ok(scan) => s.present_agent_import_dialog(Rc::new(scan)),
                    Err(e) => s.show_error("スキャンエラー", &e.to_string()),
                }
                glib::ControlFlow::Break
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                s.storage.import_local_btn.set_sensitive(true);
                s.storage.import_dir_btn.set_sensitive(true);
                glib::ControlFlow::Break
            }
        });
    }

    fn present_agent_import_dialog(self: &Rc<Self>, scan: Rc<AgentImportScan>) {
        let mut default_kinds = HashSet::new();
        if scan.is_shared_archive {
            default_kinds.insert("note".to_string());
        } else {
            default_kinds.insert("memory".to_string());
            default_kinds.insert("summary".to_string());
            if scan
                .candidates
                .iter()
                .all(|c| c.kind == "session")
            {
                default_kinds.insert("session".to_string());
            }
        }

        let selected_ids: Rc<RefCell<HashSet<String>>> = Rc::new(RefCell::new(
            scan.candidates
                .iter()
                .filter(|c| default_kinds.contains(&c.kind))
                .map(|c| c.doc_id.clone())
                .collect(),
        ));

        let new_cnt = scan
            .candidates
            .iter()
            .filter(|c| c.existing_status == CandidateConflictStatus::New)
            .count();
        let conf_cnt = scan
            .candidates
            .iter()
            .filter(|c| c.existing_status == CandidateConflictStatus::Conflict)
            .count();
        let same_cnt = scan
            .candidates
            .iter()
            .filter(|c| c.existing_status == CandidateConflictStatus::Unchanged)
            .count();

        let body = format!(
            "スキャン元: {}\n検出合計 {} 件（新規 {new_cnt} / 競合 {conf_cnt} / 同一 {same_cnt}）",
            scan.origin_label,
            scan.candidates.len()
        );
        let dlg = adw::AlertDialog::new(Some("AI 記憶を共有ノートへ取り込み"), Some(&body));
        let bx = make_box(true, 8, "");
        bx.set_size_request(560, -1);

        // ソース絞り込みチェック
        bx.append(&make_field_label_left("取り込み対象のソース:"));
        let src_flow = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .max_children_per_line(4)
            .column_spacing(8)
            .row_spacing(4)
            .build();
        let mut src_checks: Vec<(String, gtk::CheckButton)> = Vec::new();
        for (src, cnt) in &scan.by_source {
            let chk = gtk::CheckButton::with_label(&format!("{} ({cnt})", source_label(src)));
            chk.set_active(true);
            src_flow.insert(&chk, -1);
            src_checks.push((src.clone(), chk));
        }
        bx.append(&src_flow);

        // 種別チェック
        bx.append(&make_field_label_left("取り込み対象の種別:"));
        let kind_flow = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .max_children_per_line(4)
            .column_spacing(8)
            .row_spacing(4)
            .build();
        let mut kind_checks: Vec<(String, gtk::CheckButton)> = Vec::new();
        for (k, lbl) in [
            ("memory", "記憶・手引き"),
            ("summary", "会話の要約"),
            ("session", "会話記録"),
            ("note", "共有ノート"),
        ] {
            let cnt = scan.by_kind.get(k).copied().unwrap_or(0);
            if cnt == 0 {
                continue;
            }
            let chk = gtk::CheckButton::with_label(&format!("{lbl} ({cnt})"));
            chk.set_active(default_kinds.contains(k));
            kind_flow.insert(&chk, -1);
            kind_checks.push((k.to_string(), chk));
        }
        bx.append(&kind_flow);

        // キーワード・一括選択バー
        let filter_row = make_box(false, 6, "");
        let filter_entry = gtk::SearchEntry::new();
        filter_entry.set_placeholder_text(Some("タイトル・ID で絞り込み…"));
        filter_entry.set_hexpand(true);
        filter_entry.add_css_class("mm-search-entry");
        filter_row.append(&filter_entry);

        let sel_all_btn = gtk::Button::with_label("全選択");
        sel_all_btn.add_css_class("mm-action");
        filter_row.append(&sel_all_btn);

        let sel_none_btn = gtk::Button::with_label("解除");
        sel_none_btn.add_css_class("mm-action");
        filter_row.append(&sel_none_btn);
        bx.append(&filter_row);

        let count_lbl = make_label("", "mm-muted", false, false, true);
        count_lbl.set_xalign(0.0);
        bx.append(&count_lbl);

        // 候補プレビュー一覧
        let sc = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .min_content_height(200)
            .max_content_height(250)
            .build();
        let lb = gtk::ListBox::new();
        lb.set_selection_mode(gtk::SelectionMode::None);
        lb.add_css_class("mm-gh-repo-list");
        sc.set_child(Some(&lb));
        bx.append(&sc);

        let src_checks_rc = Rc::new(src_checks);
        let kind_checks_rc = Rc::new(kind_checks);

        let matching_indices = {
            let scan_c = scan.clone();
            let src_c = src_checks_rc.clone();
            let kind_c = kind_checks_rc.clone();
            let fe_c = filter_entry.clone();
            Rc::new(move || -> Vec<usize> {
                let active_srcs: HashSet<String> = src_c
                    .iter()
                    .filter(|(_, c)| c.is_active())
                    .map(|(s, _)| s.clone())
                    .collect();
                let active_kinds: HashSet<String> = kind_c
                    .iter()
                    .filter(|(_, c)| c.is_active())
                    .map(|(k, _)| k.clone())
                    .collect();
                let q = fe_c.text().trim().to_lowercase();
                scan_c
                    .candidates
                    .iter()
                    .enumerate()
                    .filter(|(_, cand)| {
                        active_srcs.contains(&cand.source)
                            && active_kinds.contains(&cand.kind)
                            && (q.is_empty()
                                || cand.title.to_lowercase().contains(&q)
                                || cand.doc_id.to_lowercase().contains(&q)
                                || cand.suggested_stem.to_lowercase().contains(&q))
                    })
                    .map(|(i, _)| i)
                    .collect()
            })
        };

        let populate_list: Rc<dyn Fn()> = {
            let scan_c = scan.clone();
            let lb_c = lb.clone();
            let sel_c = selected_ids.clone();
            let count_c = count_lbl.clone();
            let match_fn = matching_indices.clone();
            Rc::new(move || {
                clear_listbox(&lb_c);
                let indices = match_fn();
                let selected_visible = {
                    let sset = sel_c.borrow();
                    indices
                        .iter()
                        .filter(|&&i| sset.contains(&scan_c.candidates[i].doc_id))
                        .count()
                };
                count_c.set_text(&format!(
                    "表示中 {} 件中 {} 件を選択中（合計選択: {} 件）",
                    indices.len(),
                    selected_visible,
                    sel_c.borrow().len()
                ));

                if indices.is_empty() {
                    append_empty_row(&lb_c, "条件に一致する記憶はありません。");
                    return;
                }
                const PREVIEW_CAP: usize = 150;
                for &idx in indices.iter().take(PREVIEW_CAP) {
                    let cand: &AgentImportCandidate = &scan_c.candidates[idx];
                    let row = gtk::ListBoxRow::new();
                    row.add_css_class("mm-gh-repo-row");
                    let rbox = make_box(false, 8, "");
                    let chk = gtk::CheckButton::new();
                    chk.set_active(sel_c.borrow().contains(&cand.doc_id));
                    chk.set_valign(gtk::Align::Center);
                    {
                        let sel_mut = sel_c.clone();
                        let did = cand.doc_id.clone();
                        let cnt_l = count_c.clone();
                        let total_vis = indices.len();
                        let scan_inner = scan_c.clone();
                        let idx_copy = indices.clone();
                        chk.connect_toggled(move |btn| {
                            {
                                let mut set = sel_mut.borrow_mut();
                                if btn.is_active() {
                                    set.insert(did.clone());
                                } else {
                                    set.remove(&did);
                                }
                            }
                            let vis_sel = {
                                let set = sel_mut.borrow();
                                idx_copy
                                    .iter()
                                    .filter(|&&i| set.contains(&scan_inner.candidates[i].doc_id))
                                    .count()
                            };
                            cnt_l.set_text(&format!(
                                "表示中 {} 件中 {} 件を選択中（合計選択: {} 件）",
                                total_vis,
                                vis_sel,
                                sel_mut.borrow().len()
                            ));
                        });
                    }
                    rbox.append(&chk);

                    let info_box = make_box(true, 2, "");
                    info_box.set_hexpand(true);
                    let title_lbl = make_label(&cand.title, "mm-row-title", false, false, true);
                    info_box.append(&title_lbl);

                    let meta = make_box(false, 5, "");
                    meta.append(&make_label(
                        source_label(&cand.source),
                        &format!("mm-badge {}", cand.source),
                        false,
                        false,
                        false,
                    ));
                    meta.append(&make_label(
                        kind_label(&cand.kind),
                        "mm-badge",
                        false,
                        false,
                        false,
                    ));
                    let (st_txt, st_cls) = match cand.existing_status {
                        CandidateConflictStatus::New => ("新規", "mm-badge shared"),
                        CandidateConflictStatus::Unchanged => ("同一", "mm-badge"),
                        CandidateConflictStatus::Conflict => ("競合", "mm-badge warn"),
                    };
                    meta.append(&make_label(st_txt, st_cls, false, false, false));
                    if cand.has_secrets {
                        meta.append(&make_label("秘密情報→伏せ字", "mm-badge warn", false, false, false));
                    }
                    let stem_lbl = make_label(
                        &format!("notes/{}.md", cand.suggested_stem),
                        "mm-muted mm-mono mm-row-id",
                        false,
                        false,
                        true,
                    );
                    stem_lbl.set_hexpand(true);
                    stem_lbl.set_xalign(1.0);
                    meta.append(&stem_lbl);
                    info_box.append(&meta);
                    rbox.append(&info_box);
                    row.set_child(Some(&rbox));
                    lb_c.append(&row);
                }
                if indices.len() > PREVIEW_CAP {
                    append_empty_row(
                        &lb_c,
                        &format!(
                            "他 {} 件はプレビュー省略中（チェックされた対象はすべて取り込まれます）",
                            indices.len() - PREVIEW_CAP
                        ),
                    );
                }
            })
        };

        populate_list();

        {
            let pop = populate_list.clone();
            filter_entry.connect_search_changed(move |_| pop());
        }
        for (_, chk) in src_checks_rc.iter() {
            let pop = populate_list.clone();
            chk.connect_toggled(move |_| pop());
        }
        for (k, chk) in kind_checks_rc.iter() {
            let pop = populate_list.clone();
            let sel_c = selected_ids.clone();
            let scan_c = scan.clone();
            let k_name = k.clone();
            chk.connect_toggled(move |btn| {
                {
                    let mut set = sel_c.borrow_mut();
                    for cand in &scan_c.candidates {
                        if cand.kind == k_name {
                            if btn.is_active() {
                                set.insert(cand.doc_id.clone());
                            } else {
                                set.remove(&cand.doc_id);
                            }
                        }
                    }
                }
                pop();
            });
        }
        {
            let pop = populate_list.clone();
            let match_fn = matching_indices.clone();
            let sel_c = selected_ids.clone();
            let scan_c = scan.clone();
            sel_all_btn.connect_clicked(move |_| {
                {
                    let mut set = sel_c.borrow_mut();
                    for idx in match_fn() {
                        set.insert(scan_c.candidates[idx].doc_id.clone());
                    }
                }
                pop();
            });
        }
        {
            let pop = populate_list.clone();
            let match_fn = matching_indices.clone();
            let sel_c = selected_ids.clone();
            let scan_c = scan.clone();
            sel_none_btn.connect_clicked(move |_| {
                {
                    let mut set = sel_c.borrow_mut();
                    for idx in match_fn() {
                        set.remove(&scan_c.candidates[idx].doc_id);
                    }
                }
                pop();
            });
        }

        // 重複・秘密情報ポリシー
        let pol_row = make_box(false, 10, "");
        let conf_col = make_box(true, 4, "");
        conf_col.set_hexpand(true);
        conf_col.append(&make_field_label_left("重複時の処理:"));
        let conflict_dd = gtk::DropDown::from_strings(&[
            "既存ノートをスキップ（安全・既定）",
            "既存ノートを上書き（旧版を履歴へ退避）",
            "別名で追加（-imported を付与）",
        ]);
        conflict_dd.add_css_class("mm-filter-dd");
        conf_col.append(&conflict_dd);
        pol_row.append(&conf_col);

        let sec_col = make_box(true, 4, "");
        sec_col.set_hexpand(true);
        sec_col.append(&make_field_label_left("秘密情報を含む項目:"));
        let secret_dd = gtk::DropDown::from_strings(&[
            "伏せ字化して取り込む（推奨）",
            "秘密情報を含む項目をスキップ",
        ]);
        secret_dd.add_css_class("mm-filter-dd");
        sec_col.append(&secret_dd);
        pol_row.append(&sec_col);
        bx.append(&pol_row);

        dlg.set_extra_child(Some(&bx));
        dlg.add_response("cancel", "キャンセル");
        dlg.add_response("import", "選択した記憶を取り込む");
        dlg.set_response_appearance("import", adw::ResponseAppearance::Suggested);
        dlg.set_default_response(Some("import"));

        let s = self.clone();
        dlg.connect_response(None, move |_, resp| {
            if resp != "import" {
                return;
            }
            let active_srcs: Vec<String> = src_checks_rc
                .iter()
                .filter(|(_, c)| c.is_active())
                .map(|(s, _)| s.clone())
                .collect();
            let active_kinds: Vec<String> = kind_checks_rc
                .iter()
                .filter(|(_, c)| c.is_active())
                .map(|(k, _)| k.clone())
                .collect();
            let chosen_ids = selected_ids.borrow().clone();
            if active_srcs.is_empty() || active_kinds.is_empty() || chosen_ids.is_empty() {
                s.toast("取り込む記憶を 1 件以上選択してください");
                return;
            }
            let conflict = match conflict_dd.selected() {
                1 => ConflictPolicy::Overwrite,
                2 => ConflictPolicy::Rename,
                _ => ConflictPolicy::Skip,
            };
            let secret_policy = match secret_dd.selected() {
                1 => ImportSecretPolicy::Skip,
                _ => ImportSecretPolicy::Redact,
            };
            let opts = AgentImportOptions {
                sources: active_srcs,
                kinds: active_kinds,
                selected_doc_ids: Some(chosen_ids),
                conflict,
                secret_policy,
                dry_run: false,
                reindex: true,
            };
            let store = s.store.clone();
            let scan_go = scan.as_ref().clone();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let r = store.import_agent_memories(&scan_go, &opts);
                let _ = tx.send(r);
            });
            s.toast("共有ノートへの取り込みを実行しています…");
            let s2 = s.clone();
            glib::timeout_add_local(Duration::from_millis(40), move || match rx.try_recv() {
                Ok(Ok(rep)) => {
                    s2.graph.dirty.set(true);
                    let cur = s2
                        .stack
                        .visible_child_name()
                        .map(|g| g.to_string())
                        .unwrap_or_else(|| "storage".into());
                    s2.activate_page(&cur);
                    if let Ok(stats) = s2.store.get_overview_stats(false) {
                        s2.update_sidebar_counts(&stats);
                    }
                    s2.toast(&format!(
                        "取り込み完了: 追加 {} / 上書き {} / 別名 {} / 同一 {} / 伏せ字 {}",
                        rep.added, rep.overwritten, rep.renamed, rep.unchanged, rep.redacted
                    ));
                    glib::ControlFlow::Break
                }
                Ok(Err(e)) => {
                    s2.show_error("取り込みエラー", &e.to_string());
                    glib::ControlFlow::Break
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
            });
        });
        dlg.present(Some(&self.window));
    }

    fn open_add_custom_source_dialog(self: &Rc<Self>) {
        let chooser = gtk::FileDialog::builder()
            .title("読み込む AI 記憶ディレクトリを選択")
            .build();
        let s = self.clone();
        chooser.select_folder(
            Some(&self.window),
            None::<&gtk::gio::Cancellable>,
            move |res| {
                let Ok(file) = res else { return };
                let Some(dir) = file.path() else {
                    s.show_error("選択エラー", "ローカルのディレクトリを選択してください。");
                    return;
                };
                let det = match s.store.inspect_custom_source_dir(&dir) {
                    Ok(d) => d,
                    Err(e) => {
                        s.show_error("ディレクトリ登録エラー", &e.to_string());
                        return;
                    }
                };

                let dlg = adw::AlertDialog::new(
                    Some("外部・カスタム記憶ディレクトリを登録"),
                    Some(&format!(
                        "選択パス: {}\n自動判別結果: {}",
                        det.path, det.summary
                    )),
                );
                let bx = make_box(true, 8, "");

                bx.append(&make_field_label_left("表示ラベル:"));
                let label_entry = make_form_entry("例: サブPCの Claude 記憶 / Cursor ルール");
                let default_label = dir
                    .file_name()
                    .and_then(|x| x.to_str())
                    .unwrap_or("外部記憶");
                label_entry.set_text(default_label);
                bx.append(&label_entry);

                bx.append(&make_field_label_left("ディレクトリの形式:"));
                let fmt_labels: Vec<&str> = CustomSourceFormat::ALL
                    .iter()
                    .map(|f| f.label_ja())
                    .collect();
                let fmt_dd = gtk::DropDown::from_strings(&fmt_labels);
                fmt_dd.add_css_class("mm-filter-dd");
                fmt_dd.set_selected(0);
                bx.append(&fmt_dd);

                bx.append(&make_field_label_left("関連プロジェクトパス（任意）:"));
                let proj_entry = make_form_entry("例: /etc/nixos（空欄でも可）");
                bx.append(&proj_entry);

                dlg.set_extra_child(Some(&bx));
                dlg.add_response("cancel", "キャンセル");
                dlg.add_response("add", "登録して索引を更新");
                dlg.set_response_appearance("add", adw::ResponseAppearance::Suggested);
                dlg.set_default_response(Some("add"));

                let s2 = s.clone();
                let dir2 = dir.clone();
                dlg.connect_response(None, move |_, resp| {
                    if resp != "add" {
                        return;
                    }
                    let label = label_entry.text().to_string();
                    let fmt = CustomSourceFormat::ALL
                        .get(fmt_dd.selected() as usize)
                        .copied()
                        .unwrap_or(CustomSourceFormat::Auto);
                    let project = proj_entry.text().to_string();

                    s2.storage.add_source_btn.set_sensitive(false);
                    s2.toast("ディレクトリを登録し、検索索引を更新しています…");
                    let store = s2.store.clone();
                    let dir_go = dir2.clone();
                    let (tx, rx) = std::sync::mpsc::channel();
                    std::thread::spawn(move || {
                        let r = store.add_custom_source(&dir_go, &label, fmt, &project);
                        let _ = tx.send(r);
                    });

                    let s3 = s2.clone();
                    glib::timeout_add_local(Duration::from_millis(40), move || match rx.try_recv() {
                        Ok(Ok(added)) => {
                            s3.storage.add_source_btn.set_sensitive(true);
                            s3.graph.dirty.set(true);
                            s3.load_storage_page();
                            if let Ok(stats) = s3.store.get_overview_stats(false) {
                                s3.update_sidebar_counts(&stats);
                            }
                            s3.toast(&format!("外部記憶ディレクトリを登録しました: {}", added.label));
                            glib::ControlFlow::Break
                        }
                        Ok(Err(e)) => {
                            s3.storage.add_source_btn.set_sensitive(true);
                            s3.show_error("登録エラー", &e.to_string());
                            glib::ControlFlow::Break
                        }
                        Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            s3.storage.add_source_btn.set_sensitive(true);
                            glib::ControlFlow::Break
                        }
                    });
                });
                dlg.present(Some(&s.window));
            },
        );
    }
}

fn make_field_label_left(text: &str) -> gtk::Label {
    let lbl = make_label(text, "mm-field-label", false, false, false);
    lbl.set_xalign(0.0);
    lbl
}

fn make_export_file_filters() -> (gtk::gio::ListStore, gtk::FileFilter) {
    let json_filter = gtk::FileFilter::new();
    json_filter.set_name(Some("AI 共有記憶エクスポート (*.json)"));
    json_filter.add_suffix("json");
    json_filter.add_mime_type("application/json");

    let all_filter = gtk::FileFilter::new();
    all_filter.set_name(Some("すべてのファイル"));
    all_filter.add_pattern("*");

    let filters = gtk::gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&json_filter);
    filters.append(&all_filter);
    (filters, json_filter)
}

// ---- Shared Layout Helpers ----

fn make_master_detail(position: i32) -> gtk::Paned {
    let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    paned.add_css_class("mm-master-detail");
    paned.set_position(position);
    paned.set_vexpand(true);
    paned.set_hexpand(true);
    paned.set_resize_start_child(false);
    paned.set_shrink_start_child(false);
    paned.set_resize_end_child(true);
    paned.set_shrink_end_child(false);
    paned
}

fn make_item_listbox() -> (gtk::ScrolledWindow, gtk::ListBox) {
    let sc = gtk::ScrolledWindow::new();
    sc.set_hscrollbar_policy(gtk::PolicyType::Never);
    sc.set_vexpand(true);
    sc.add_css_class("mm-list-scroll");
    let lb = gtk::ListBox::new();
    lb.set_selection_mode(gtk::SelectionMode::Single);
    lb.add_css_class("mm-item-list");
    sc.set_child(Some(&lb));
    (sc, lb)
}

fn make_doc_editor(editable: bool, min_height: i32, flush: bool) -> (gtk::ScrolledWindow, gtk::TextView) {
    let (scroll, tv) = make_text_editor(editable, min_height);
    tv.set_left_margin(18);
    tv.set_right_margin(18);
    tv.set_top_margin(14);
    tv.set_bottom_margin(18);
    tv.set_pixels_below_lines(2);
    tv.set_pixels_inside_wrap(2);
    if flush {
        scroll.add_css_class("mm-editor-flush");
    }
    (scroll, tv)
}

fn make_snippet_label(text: &str) -> gtk::Label {
    let lbl = make_label(text, "mm-muted mm-row-snippet", true, false, true);
    lbl.set_lines(2);
    lbl
}

fn make_row_head(title: &str, date: &str) -> gtk::Box {
    let top = make_box(false, 8, "");
    let title_lbl = make_label(title, "mm-row-title", false, false, true);
    title_lbl.set_hexpand(true);
    top.append(&title_lbl);
    if !date.is_empty() {
        let date_lbl = make_label(date, "mm-muted mm-row-date", false, false, false);
        date_lbl.set_xalign(1.0);
        top.append(&date_lbl);
    }
    top
}

fn append_empty_row(lb: &gtk::ListBox, msg: &str) {
    let row = gtk::ListBoxRow::new();
    row.set_selectable(false);
    row.set_activatable(false);
    row.add_css_class("mm-empty-row");
    let lbl = make_label(msg, "mm-muted", true, false, false);
    lbl.set_margin_top(12);
    lbl.set_margin_bottom(12);
    row.set_child(Some(&lbl));
    lb.append(&row);
}

fn select_first_selectable(lb: &gtk::ListBox) {
    if let Some(first) = lb.row_at_index(0) {
        if first.is_selectable() {
            lb.select_row(Some(&first));
        }
    }
}

fn make_list_pane(min_width: i32, toolbar: &gtk::Box, sc: &gtk::ScrolledWindow) -> gtk::Box {
    let pane = make_box(true, 0, "mm-list-pane");
    pane.set_size_request(min_width, -1);
    pane.append(toolbar);
    pane.append(sc);
    pane
}

fn make_field_label(text: &str) -> gtk::Label {
    let lbl = make_label(text, "mm-field-label", false, false, false);
    lbl.set_xalign(1.0);
    lbl.set_valign(gtk::Align::Center);
    lbl
}

pub(crate) fn make_form_entry(placeholder: &str) -> gtk::Entry {
    let e = gtk::Entry::new();
    e.set_placeholder_text(Some(placeholder));
    e.set_hexpand(true);
    e.add_css_class("mm-input");
    e
}

pub(crate) fn make_settings_section_header(title: &str) -> gtk::Box {
    let row = make_box(false, 8, "");
    let lbl = make_label(title, "mm-settings-section-title", false, false, false);
    lbl.set_hexpand(true);
    lbl.set_valign(gtk::Align::Center);
    row.append(&lbl);
    row
}

pub(crate) fn make_metric_tile(label: &str) -> (gtk::Box, gtk::Label, gtk::Label) {
    let tile = make_box(true, 3, "mm-metric-tile");
    tile.append(&make_label(label, "mm-metric-label", false, false, true));
    let val = make_label("—", "mm-metric-value", false, false, true);
    tile.append(&val);
    let sub = make_label("", "mm-muted", false, false, true);
    tile.append(&sub);
    (tile, val, sub)
}

fn make_icon_compose_button(tooltip: &str) -> gtk::Button {
    let btn = gtk::Button::builder()
        .icon_name("list-add-symbolic")
        .tooltip_text(tooltip)
        .build();
    btn.add_css_class("mm-action");
    btn.add_css_class("mm-icon-btn");
    btn
}

// ---- Application Entry ----

fn parse_cli_route(args: &[std::ffi::OsString]) -> (bool, bool, bool, Option<String>) {
    let mut open_graph = false;
    let mut open_github = false;
    let mut open_storage = false;
    let mut focus_id: Option<String> = None;
    let mut idx = 0usize;
    while idx < args.len() {
        let arg = args[idx].to_string_lossy();
        if arg == "--graph" {
            open_graph = true;
        } else if arg == "--github" {
            open_github = true;
        } else if arg == "--storage" {
            open_storage = true;
        } else if arg == "--focus" {
            if let Some(next) = args.get(idx + 1) {
                let id = next.to_string_lossy();
                if !id.is_empty() {
                    open_graph = true;
                    focus_id = Some(id.into_owned());
                }
                idx += 1;
            }
        } else if let Some(id) = arg.strip_prefix("--focus=") {
            if !id.is_empty() {
                open_graph = true;
                focus_id = Some(id.to_string());
            }
        }
        idx += 1;
    }
    (open_graph, open_github, open_storage, focus_id)
}

pub fn build_and_run(
    smoke_test: bool,
    start_graph: bool,
    start_github: bool,
    start_storage: bool,
    focus_doc_id: Option<String>,
) -> i32 {
    let flags = if smoke_test {
        gtk::gio::ApplicationFlags::NON_UNIQUE
    } else {
        gtk::gio::ApplicationFlags::HANDLES_COMMAND_LINE
    };
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(flags)
        .build();

    let state_cell: Rc<RefCell<Option<Rc<AppState>>>> = Rc::new(RefCell::new(None));
    let pending_route: Rc<RefCell<Option<(bool, bool, bool, Option<String>)>>> =
        Rc::new(RefCell::new(None));
    let sc_clone = state_cell.clone();
    let pending_act = pending_route.clone();
    let init_focus_doc_id = focus_doc_id.clone();

    if !smoke_test {
        let pending_cmd = pending_route.clone();
        let sc_cmd = state_cell.clone();
        app.connect_command_line(move |app_ref, cli| {
            let args = cli.arguments();
            let (open_graph, open_github, open_storage, focus) = parse_cli_route(&args);
            *pending_cmd.borrow_mut() = Some((open_graph, open_github, open_storage, focus));
            app_ref.activate();
            if let Some((open_graph, open_github, open_storage, focus)) =
                pending_cmd.borrow_mut().take()
            {
                if let Some(ref st) = *sc_cmd.borrow() {
                    if open_graph || focus.is_some() {
                        if focus.is_some() {
                            st.graph.dirty.set(true);
                        }
                        st.switch_to_page("graph");
                        if let Some(ref id) = focus {
                            st.graph.canvas.select_and_focus_node(id);
                        }
                    } else if open_github {
                        st.switch_to_page("github");
                    } else if open_storage {
                        st.switch_to_page("storage");
                    }
                    st.window.present();
                }
            }
            0
        });
    }

    app.connect_activate(move |app_ref| {
        if let Some(ref existing) = *sc_clone.borrow() {
            existing.window.present();
            return;
        }
        glib::set_application_name("AI 共有記憶");
        let _ = install_style(None);

        let window = adw::ApplicationWindow::builder()
            .application(app_ref)
            .title("AI 共有記憶")
            .default_width(1240)
            .default_height(840)
            .icon_name(APP_ID)
            .build();
        window.set_size_request(760, 500);
        window.add_css_class("memory-manager");

        let toast_overlay = adw::ToastOverlay::new();
        window.set_content(Some(&toast_overlay));

        let split = adw::OverlaySplitView::builder()
            .min_sidebar_width(216.0)
            .max_sidebar_width(248.0)
            .sidebar_width_fraction(0.20)
            .build();
        split.add_css_class("mm-split");
        toast_overlay.set_child(Some(&split));

        let bp = adw::Breakpoint::new(adw::BreakpointCondition::parse("max-width: 900sp").unwrap());
        bp.add_setter(&split, "collapsed", Some(&true.to_value()));
        window.add_breakpoint(bp);

        // ---- Sidebar ----
        let sidebar = adw::ToolbarView::new();
        sidebar.add_css_class("mm-sidebar");

        let side_hdr = adw::HeaderBar::builder()
            .show_title(false)
            .show_end_title_buttons(false)
            .build();
        side_hdr.add_css_class("mm-sidebar-header");
        side_hdr.set_title_widget(Some(&gtk::Box::new(gtk::Orientation::Horizontal, 0)));
        sidebar.add_top_bar(&side_hdr);

        let sidebar_list = gtk::ListBox::new();
        sidebar_list.add_css_class("navigation-sidebar");
        sidebar_list.add_css_class("mm-sidebar-list");
        sidebar_list.set_selection_mode(gtk::SelectionMode::Single);
        sidebar_list.set_activate_on_single_click(true);

        let mut nav_rows = HashMap::new();
        let mut nav_row_order = Vec::new();
        let mut nav_counts = HashMap::new();

        for (sec_idx, &(sec_title, items)) in SECTIONS.iter().enumerate() {
            for (item_idx, &(pid, icon_name, label)) in items.iter().enumerate() {
                let row = gtk::ListBoxRow::new();
                row.add_css_class("mm-sidebar-row");

                let inner = make_box(false, 9, "");
                inner.set_valign(gtk::Align::Center);
                let icon = gtk::Image::from_icon_name(icon_name);
                icon.add_css_class("mm-nav-icon");
                inner.append(&icon);

                let text_lbl = make_label(label, "mm-nav-label", false, false, true);
                text_lbl.set_hexpand(true);
                inner.append(&text_lbl);

                let count_lbl = make_label("", "mm-nav-count", false, false, false);
                count_lbl.set_xalign(1.0);
                count_lbl.set_visible(false);
                inner.append(&count_lbl);

                row.set_child(Some(&inner));

                if item_idx == 0 {
                    let hdr = make_label(
                        sec_title,
                        if sec_idx == 0 {
                            "mm-sidebar-section mm-sidebar-section-first"
                        } else {
                            "mm-sidebar-section"
                        },
                        false,
                        false,
                        true,
                    );
                    row.set_header(Some(&hdr));
                }

                sidebar_list.append(&row);
                nav_rows.insert(pid, row);
                nav_row_order.push(pid);
                nav_counts.insert(pid, count_lbl);
            }
        }

        let side_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&sidebar_list)
            .build();
        sidebar.set_content(Some(&side_scroll));

        let footer_box = make_box(true, 0, "mm-sidebar-footer");
        let sidebar_status_btn = gtk::Button::new();
        sidebar_status_btn.add_css_class("mm-sidebar-status-btn");
        let status_row = make_box(false, 8, "");
        status_row.set_valign(gtk::Align::Center);
        let sidebar_status_dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        sidebar_status_dot.add_css_class("mm-status-dot");
        sidebar_status_dot.set_valign(gtk::Align::Center);
        status_row.append(&sidebar_status_dot);
        let sidebar_status_label = make_label("索引を確認中…", "", false, false, true);
        sidebar_status_label.set_hexpand(true);
        status_row.append(&sidebar_status_label);
        sidebar_status_btn.set_child(Some(&status_row));
        footer_box.append(&sidebar_status_btn);
        sidebar.add_bottom_bar(&footer_box);

        split.set_sidebar(Some(&sidebar));

        // ---- Main Unified Toolbar & Stack ----
        let main_view = adw::ToolbarView::new();
        main_view.add_css_class("mm-main-view");
        let header = adw::HeaderBar::builder().show_title(true).build();
        header.add_css_class("mm-header");

        let title_box = make_box(true, 0, "");
        title_box.set_valign(gtk::Align::Center);
        let toolbar_title = make_label("横断検索", "mm-toolbar-title", false, false, true);
        toolbar_title.set_xalign(0.5);
        let toolbar_subtitle =
            make_label("4 つの AI と共有ノートを検索", "mm-toolbar-subtitle", false, false, true);
        toolbar_subtitle.set_xalign(0.5);
        title_box.append(&toolbar_title);
        title_box.append(&toolbar_subtitle);
        header.set_title_widget(Some(&title_box));

        let sidebar_toggle = gtk::ToggleButton::builder()
            .icon_name("sidebar-show-symbolic")
            .tooltip_text("サイドバーを切り替え (Ctrl+\\)")
            .build();
        sidebar_toggle.add_css_class("mm-toolbar-btn");
        split
            .bind_property("show-sidebar", &sidebar_toggle, "active")
            .flags(glib::BindingFlags::BIDIRECTIONAL | glib::BindingFlags::SYNC_CREATE)
            .build();
        header.pack_start(&sidebar_toggle);

        let export_toolbar_btn = gtk::Button::builder()
            .icon_name("document-save-symbolic")
            .tooltip_text("共有記憶をエクスポート (Ctrl+Shift+E)")
            .build();
        export_toolbar_btn.add_css_class("mm-toolbar-capsule-btn");
        export_toolbar_btn.add_css_class("left");
        let io_sep = gtk::Box::new(gtk::Orientation::Vertical, 0);
        io_sep.add_css_class("mm-toolbar-capsule-sep");
        let import_toolbar_btn = gtk::Button::builder()
            .icon_name("document-open-symbolic")
            .tooltip_text("エクスポートした記憶データをインポート (Ctrl+Shift+I)")
            .build();
        import_toolbar_btn.add_css_class("mm-toolbar-capsule-btn");
        import_toolbar_btn.add_css_class("right");
        let io_capsule = make_box(false, 0, "mm-toolbar-capsule");
        io_capsule.set_valign(gtk::Align::Center);
        io_capsule.append(&export_toolbar_btn);
        io_capsule.append(&io_sep);
        io_capsule.append(&import_toolbar_btn);

        let capsule = make_box(false, 0, "mm-toolbar-capsule");
        capsule.set_valign(gtk::Align::Center);
        let refresh_btn = gtk::Button::builder()
            .icon_name("view-refresh-symbolic")
            .tooltip_text("索引を更新して再読み込み (Ctrl+R)")
            .build();
        refresh_btn.add_css_class("mm-toolbar-capsule-btn");
        refresh_btn.add_css_class("left");
        let sep = gtk::Box::new(gtk::Orientation::Vertical, 0);
        sep.add_css_class("mm-toolbar-capsule-sep");
        let new_note_btn = gtk::Button::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text("新しい共有ノートを作成 (Ctrl+N)")
            .build();
        new_note_btn.add_css_class("mm-toolbar-capsule-btn");
        new_note_btn.add_css_class("right");
        capsule.append(&refresh_btn);
        capsule.append(&sep);
        capsule.append(&new_note_btn);
        header.pack_end(&capsule);
        header.pack_end(&io_capsule);

        main_view.add_top_bar(&header);

        let stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .transition_duration(120)
            .build();
        main_view.set_content(Some(&stack));
        split.set_content(Some(&main_view));

        let store = MemoryStore::from_env();
        let st_weak: Rc<RefCell<Option<Weak<AppState>>>> = Rc::new(RefCell::new(None));

        let (search_page, search_w) = build_search_page();
        let (graph_page, graph_w) = {
            let store_for_build = store.clone();
            let store_for_fetch = store.clone();
            let weak_for_open = st_weak.clone();
            let weak_for_corr = st_weak.clone();
            build_graph_page(
                Rc::new(move |opts| store_for_build.build_graph(&opts).unwrap_or_default()),
                Rc::new(move |doc_id| store_for_fetch.get_doc(doc_id).ok().flatten()),
                Rc::new(move |doc_id| {
                    if let Some(st) = weak_for_open.borrow().as_ref().and_then(Weak::upgrade) {
                        st.open_doc_in_native_view(doc_id);
                    }
                }),
                Rc::new(move |doc_id| {
                    if let Some(st) = weak_for_corr.borrow().as_ref().and_then(Weak::upgrade) {
                        if let Ok(Some(d)) = st.store.get_doc(doc_id) {
                            st.open_correction_for_doc(&d);
                        }
                    }
                }),
            )
        };
        let (shared_page, shared_w) = build_shared_page();
        let (history_page, history_w) = build_history_page();
        let (trash_page, trash_w) = build_trash_page();
        let (claude_page, claude_w) = build_claude_page();
        let (codex_page, codex_w) = build_codex_page();
        let (opencode_page, opencode_w) = build_opencode_page();
        let (agy_page, agy_w) = build_antigravity_page();
        let (github_page, github_w) = build_github_page(&store);
        let (storage_page, storage_w) = build_storage_page();
        let (config_page, config_w) = build_config_page(&store);
        let (index_page, index_w) = build_index_page(&store);

        stack.add_named(&search_page, Some("search"));
        stack.add_named(&graph_page, Some("graph"));
        stack.add_named(&shared_page, Some("shared"));
        stack.add_named(&history_page, Some("history"));
        stack.add_named(&trash_page, Some("trash"));
        stack.add_named(&claude_page, Some("claude"));
        stack.add_named(&codex_page, Some("codex"));
        stack.add_named(&opencode_page, Some("opencode"));
        stack.add_named(&agy_page, Some("antigravity"));
        stack.add_named(&github_page, Some("github"));
        stack.add_named(&storage_page, Some("storage"));
        stack.add_named(&config_page, Some("config"));
        stack.add_named(&index_page, Some("index"));

        let st = Rc::new(AppState {
            store,
            window: window.clone(),
            toast_overlay,
            split,
            stack,
            sidebar_list,
            nav_rows,
            nav_row_order,
            nav_counts,
            syncing_nav: Cell::new(false),
            sidebar_status_btn,
            sidebar_status_dot,
            sidebar_status_label,
            toolbar_title,
            toolbar_subtitle,
            last_stats: RefCell::new(None),
            last_gh_env: RefCell::new(None),
            last_gh_watcher: Cell::new(WatcherServiceState::Unknown),
            smoke_test,
            search: search_w,
            graph: graph_w,
            shared: shared_w,
            history: history_w,
            trash: trash_w,
            claude: claude_w,
            codex: codex_w,
            opencode: opencode_w,
            agy: agy_w,
            github: github_w,
            storage: storage_w,
            config: config_w,
            index: index_w,
        });
        *st_weak.borrow_mut() = Some(Rc::downgrade(&st));

        connect_all_signals(
            &st,
            &new_note_btn,
            &refresh_btn,
            &export_toolbar_btn,
            &import_toolbar_btn,
        );
        register_shortcuts(app_ref, &st);

        let route = pending_act.borrow_mut().take().unwrap_or_else(|| {
            (
                start_graph,
                start_github,
                start_storage,
                init_focus_doc_id.clone(),
            )
        });
        if route.0 || route.3.is_some() {
            if route.3.is_some() {
                st.graph.dirty.set(true);
            }
            st.switch_to_page("graph");
            if let Some(ref id) = route.3 {
                st.graph.canvas.select_and_focus_node(id);
            }
        } else if route.1 {
            st.switch_to_page("github");
        } else if route.2 {
            st.switch_to_page("storage");
        } else {
            st.switch_to_page("search");
            st.load_search_results(true);
        }
        window.present();

        if smoke_test {
            let st_smoke = st.clone();
            let app_quit = app_ref.clone();
            glib::timeout_add_local_once(Duration::from_millis(180), move || {
                for pid in [
                    "graph",
                    "shared",
                    "history",
                    "trash",
                    "claude",
                    "codex",
                    "opencode",
                    "antigravity",
                    "github",
                    "storage",
                    "config",
                    "index",
                    "search",
                ] {
                    st_smoke.switch_to_page(pid);
                }
                st_smoke.window.close();
                app_quit.quit();
            });
        }

        *sc_clone.borrow_mut() = Some(st);
    });

    if smoke_test {
        app.run_with_args::<&str>(&[]).into()
    } else {
        let mut launch_args = vec!["agent-memory-manager".to_string()];
        if start_graph || focus_doc_id.is_some() {
            launch_args.push("--graph".to_string());
        }
        if start_github {
            launch_args.push("--github".to_string());
        }
        if start_storage {
            launch_args.push("--storage".to_string());
        }
        if let Some(ref id) = focus_doc_id {
            launch_args.push("--focus".to_string());
            launch_args.push(id.clone());
        }
        app.run_with_args(&launch_args).into()
    }
}

fn register_shortcuts(app: &adw::Application, st: &Rc<AppState>) {
    let win = &st.window;

    let act_new = gtk::gio::SimpleAction::new("new-note", None);
    {
        let s = st.clone();
        act_new.connect_activate(move |_, _| {
            s.open_new_shared_note("", "/etc/nixos", "", "", "");
        });
    }
    win.add_action(&act_new);
    app.set_accels_for_action("win.new-note", &["<Primary>n"]);

    let act_refresh = gtk::gio::SimpleAction::new("refresh-index", None);
    {
        let s = st.clone();
        act_refresh.connect_activate(move |_, _| {
            match s.store.refresh_index(false) {
                Ok((_, total)) => s.toast(&format!("索引を更新しました（全 {total} 件）")),
                Err(e) => s.toast(&format!("更新エラー: {e}")),
            }
            let cur = s
                .stack
                .visible_child_name()
                .map(|g| g.to_string())
                .unwrap_or_else(|| "search".into());
            s.graph.dirty.set(true);
            s.activate_page(&cur);
        });
    }
    win.add_action(&act_refresh);
    app.set_accels_for_action("win.refresh-index", &["<Primary>r", "F5"]);

    let act_graph = gtk::gio::SimpleAction::new("open-graph", None);
    {
        let s = st.clone();
        act_graph.connect_activate(move |_, _| {
            s.switch_to_page("graph");
        });
    }
    win.add_action(&act_graph);
    app.set_accels_for_action("win.open-graph", &["<Primary>g"]);

    let act_search = gtk::gio::SimpleAction::new("focus-search", None);
    {
        let s = st.clone();
        act_search.connect_activate(move |_, _| {
            s.focus_current_search();
        });
    }
    win.add_action(&act_search);
    app.set_accels_for_action("win.focus-search", &["<Primary>f"]);

    let act_save = gtk::gio::SimpleAction::new("save-current", None);
    {
        let s = st.clone();
        act_save.connect_activate(move |_, _| {
            s.trigger_save_current();
        });
    }
    win.add_action(&act_save);
    app.set_accels_for_action("win.save-current", &["<Primary>s"]);

    let act_sidebar = gtk::gio::SimpleAction::new("toggle-sidebar", None);
    {
        let s = st.clone();
        act_sidebar.connect_activate(move |_, _| {
            let cur = s.split.shows_sidebar();
            s.split.set_show_sidebar(!cur);
        });
    }
    win.add_action(&act_sidebar);
    app.set_accels_for_action("win.toggle-sidebar", &["<Primary>backslash", "F9"]);

    let act_export = gtk::gio::SimpleAction::new("export-memory", None);
    {
        let s = st.clone();
        act_export.connect_activate(move |_, _| {
            s.open_export_dialog();
        });
    }
    win.add_action(&act_export);
    app.set_accels_for_action("win.export-memory", &["<Primary><Shift>e"]);

    let act_import = gtk::gio::SimpleAction::new("import-memory", None);
    {
        let s = st.clone();
        act_import.connect_activate(move |_, _| {
            s.open_import_dialog();
        });
    }
    win.add_action(&act_import);
    app.set_accels_for_action("win.import-memory", &["<Primary><Shift>i"]);

    let act_gh_sync = gtk::gio::SimpleAction::new("github-sync", None);
    {
        let s = st.clone();
        act_gh_sync.connect_activate(move |_, _| {
            let cur = s
                .stack
                .visible_child_name()
                .map(|g| g.to_string())
                .unwrap_or_default();
            if cur == "github" {
                s.run_github_sync_async(true);
            } else if s.store.paths().github_config().is_file() {
                s.run_github_sync_async(false);
            } else {
                s.switch_to_page("github");
                s.toast("GitHub 連携が未設定です。手順に沿って設定してください");
            }
        });
    }
    win.add_action(&act_gh_sync);
    app.set_accels_for_action("win.github-sync", &["<Primary><Shift>b"]);
}

// ---- Page Builders ----

fn build_search_page() -> (gtk::Widget, SearchWidgets) {
    let paned = make_master_detail(360);

    let toolbar = make_box(true, 7, "mm-list-toolbar");
    let entry = gtk::SearchEntry::new();
    entry.set_placeholder_text(Some("キーワード・記憶 ID で検索…"));
    entry.set_hexpand(true);
    entry.add_css_class("mm-search-entry");
    toolbar.append(&entry);

    let filters = make_box(false, 6, "");
    let source_dd = gtk::DropDown::from_strings(&[
        "全ソース",
        "共有ノート",
        "Claude Code",
        "Codex",
        "OpenCode",
        "Antigravity",
        "外部記憶",
    ]);
    source_dd.set_hexpand(true);
    source_dd.add_css_class("mm-filter-dd");
    filters.append(&source_dd);

    let kind_dd = gtk::DropDown::from_strings(&[
        "全種別",
        "共有ノート",
        "記憶・手引き",
        "会話の要約",
        "会話記録",
    ]);
    kind_dd.set_hexpand(true);
    kind_dd.add_css_class("mm-filter-dd");
    filters.append(&kind_dd);
    toolbar.append(&filters);

    let (left_sc, listbox) = make_item_listbox();
    paned.set_start_child(Some(&make_list_pane(310, &toolbar, &left_sc)));

    let right = make_box(true, 0, "mm-detail-pane");
    let dhead = make_box(true, 5, "mm-detail-header");
    let dbar = make_box(false, 8, "");
    let detail_title = make_label("項目を選択してください", "mm-detail-title", false, false, true);
    detail_title.set_hexpand(true);
    detail_title.set_valign(gtk::Align::Center);
    dbar.append(&detail_title);

    let open_shared_btn = gtk::Button::with_label("共有ノートで編集");
    open_shared_btn.add_css_class("mm-primary");
    open_shared_btn.set_visible(false);
    dbar.append(&open_shared_btn);

    let save_md_btn = gtk::Button::with_label("保存");
    save_md_btn.set_tooltip_text(Some("Markdown を直接保存 (Ctrl+S)"));
    save_md_btn.add_css_class("mm-primary");
    save_md_btn.set_visible(false);
    dbar.append(&save_md_btn);

    let full_session_btn = gtk::Button::with_label("会話全文");
    full_session_btn.set_tooltip_text(Some("会話の全メッセージ履歴を読み込む"));
    full_session_btn.add_css_class("mm-action");
    full_session_btn.set_visible(false);
    dbar.append(&full_session_btn);

    let graph_btn = gtk::Button::with_label("グラフ");
    graph_btn.set_tooltip_text(Some("この記憶を中心にローカルグラフを開く"));
    graph_btn.add_css_class("mm-action");
    graph_btn.set_sensitive(false);
    dbar.append(&graph_btn);

    let correct_btn = gtk::Button::with_label("訂正ノート作成");
    correct_btn.set_tooltip_text(Some("この記憶に対する訂正・補足ノートを作成"));
    correct_btn.add_css_class("mm-action");
    correct_btn.set_sensitive(false);
    dbar.append(&correct_btn);
    dhead.append(&dbar);

    let detail_meta = make_label("", "mm-muted", true, true, false);
    dhead.append(&detail_meta);
    let detail_path = make_label("", "mm-muted mm-mono mm-row-id", true, true, false);
    dhead.append(&detail_path);
    right.append(&dhead);

    let (tv_sc, detail_tv) = make_doc_editor(false, 240, true);
    right.append(&tv_sc);
    paned.set_end_child(Some(&right));

    (
        paned.upcast(),
        SearchWidgets {
            entry,
            source_dd,
            kind_dd,
            listbox,
            detail_title,
            detail_meta,
            detail_path,
            detail_tv,
            open_shared_btn,
            save_md_btn,
            full_session_btn,
            graph_btn,
            correct_btn,
            row_ids: RefCell::new(Vec::new()),
            current_doc: RefCell::new(None),
        },
    )
}

fn build_shared_page() -> (gtk::Widget, SharedWidgets) {
    let paned = make_master_detail(340);

    let toolbar = make_box(true, 7, "mm-list-toolbar");
    let srow = make_box(false, 6, "");
    let filter_entry = gtk::SearchEntry::new();
    filter_entry.set_placeholder_text(Some("共有ノートを絞り込み…"));
    filter_entry.set_hexpand(true);
    filter_entry.add_css_class("mm-search-entry");
    srow.append(&filter_entry);
    let import_btn = gtk::Button::builder()
        .icon_name("folder-download-symbolic")
        .tooltip_text("既存の AI 記憶・外部フォルダから共有ノートへ取り込む")
        .build();
    import_btn.add_css_class("mm-action");
    import_btn.add_css_class("mm-icon-btn");
    srow.append(&import_btn);
    let new_btn = make_icon_compose_button("新しい共有ノートを作成");
    srow.append(&new_btn);
    toolbar.append(&srow);

    let (sc, listbox) = make_item_listbox();
    paned.set_start_child(Some(&make_list_pane(290, &toolbar, &sc)));

    let right = make_box(true, 0, "mm-detail-pane");
    let dhead = make_box(true, 5, "mm-detail-header");
    let ab = make_box(false, 7, "");
    let save_btn = gtk::Button::with_label("保存");
    save_btn.set_tooltip_text(Some("保存（旧版は自動で history/ に退避されます） (Ctrl+S)"));
    save_btn.add_css_class("mm-primary");
    ab.append(&save_btn);

    let raw_toggle = gtk::ToggleButton::with_label("Raw");
    raw_toggle.set_tooltip_text(Some("Markdown 原文 (Frontmatter 含む) を直接編集"));
    raw_toggle.add_css_class("mm-action");
    ab.append(&raw_toggle);

    let view_hist_btn = gtk::Button::with_label("履歴");
    view_hist_btn.set_tooltip_text(Some("このノートの変更履歴を見る"));
    view_hist_btn.add_css_class("mm-action");
    view_hist_btn.set_sensitive(false);
    ab.append(&view_hist_btn);

    let graph_btn = gtk::Button::with_label("グラフ");
    graph_btn.set_tooltip_text(Some("この共有ノートを中心にローカルグラフを開く"));
    graph_btn.add_css_class("mm-action");
    graph_btn.set_sensitive(false);
    ab.append(&graph_btn);

    let sp = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    sp.set_hexpand(true);
    ab.append(&sp);

    let forget_btn = gtk::Button::with_label("ゴミ箱へ");
    forget_btn.set_tooltip_text(Some("共有ノートをゴミ箱へ移動 (memory_forget)"));
    forget_btn.add_css_class("mm-danger");
    forget_btn.set_sensitive(false);
    ab.append(&forget_btn);
    dhead.append(&ab);

    let meta_label = make_label("新規作成モード", "mm-muted mm-mono", true, true, false);
    dhead.append(&meta_label);
    right.append(&dhead);

    let inspector = make_box(true, 0, "mm-inspector");
    let form_grid = gtk::Grid::builder()
        .column_spacing(10)
        .row_spacing(7)
        .build();
    let name_entry = make_form_entry("例: fan-pump-min-duty（英数字・日本語・ハイフン可）");
    let desc_entry = make_form_entry("1行の説明（300文字以内・必須）");
    let type_dd = gtk::DropDown::from_strings(&NOTE_TYPES);
    type_dd.set_selected(2);
    type_dd.set_hexpand(true);
    type_dd.add_css_class("mm-filter-dd");
    let project_entry = make_form_entry("例: /etc/nixos");
    let agent_entry = make_form_entry("例: user, claude, codex, opencode, antigravity");
    agent_entry.set_text("user");
    let corrects_entry = make_form_entry("訂正する記憶 ID（カンマ区切り、任意）");

    form_grid.attach(&make_field_label("ノート名"), 0, 0, 1, 1);
    form_grid.attach(&name_entry, 1, 0, 3, 1);
    form_grid.attach(&make_field_label("説明"), 0, 1, 1, 1);
    form_grid.attach(&desc_entry, 1, 1, 3, 1);
    form_grid.attach(&make_field_label("種類"), 0, 2, 1, 1);
    form_grid.attach(&type_dd, 1, 2, 1, 1);
    form_grid.attach(&make_field_label("プロジェクト"), 2, 2, 1, 1);
    form_grid.attach(&project_entry, 3, 2, 1, 1);
    form_grid.attach(&make_field_label("作成/更新者"), 0, 3, 1, 1);
    form_grid.attach(&agent_entry, 1, 3, 1, 1);
    form_grid.attach(&make_field_label("訂正対象"), 2, 3, 1, 1);
    form_grid.attach(&corrects_entry, 3, 3, 1, 1);
    inspector.append(&form_grid);
    right.append(&inspector);

    let (body_sc, body_tv) = make_doc_editor(true, 240, true);
    right.append(&body_sc);
    paned.set_end_child(Some(&right));

    (
        paned.upcast(),
        SharedWidgets {
            filter_entry,
            import_btn,
            new_btn,
            save_btn,
            listbox,
            raw_toggle,
            inspector,
            name_entry,
            desc_entry,
            type_dd,
            project_entry,
            agent_entry,
            corrects_entry,
            body_tv,
            meta_label,
            graph_btn,
            forget_btn,
            view_hist_btn,
            items: RefCell::new(Vec::new()),
            selected_stem: RefCell::new(None),
        },
    )
}

fn build_history_page() -> (gtk::Widget, HistoryWidgets) {
    let paned = make_master_detail(350);

    let toolbar = make_box(true, 7, "mm-list-toolbar");
    let filter_entry = gtk::SearchEntry::new();
    filter_entry.set_placeholder_text(Some("ノート名や説明で履歴を絞り込み…"));
    filter_entry.set_hexpand(true);
    filter_entry.add_css_class("mm-search-entry");
    toolbar.append(&filter_entry);

    let (sc, listbox) = make_item_listbox();
    paned.set_start_child(Some(&make_list_pane(290, &toolbar, &sc)));

    let right = make_box(true, 0, "mm-detail-pane");
    let dhead = make_box(true, 5, "mm-detail-header");
    let bar = make_box(false, 8, "");
    let detail_title =
        make_label("履歴ファイルを選択してください", "mm-detail-title", false, false, true);
    detail_title.set_hexpand(true);
    detail_title.set_valign(gtk::Align::Center);
    bar.append(&detail_title);

    let diff_toggle = gtk::ToggleButton::with_label("差分");
    diff_toggle.set_tooltip_text(Some("現在の共有ノートとの差分 (Diff) を表示"));
    diff_toggle.add_css_class("mm-action");
    bar.append(&diff_toggle);

    let restore_btn = gtk::Button::with_label("復元");
    restore_btn.set_tooltip_text(Some("この版を現在の共有ノートへ復元"));
    restore_btn.add_css_class("mm-primary");
    restore_btn.set_sensitive(false);
    bar.append(&restore_btn);

    let delete_btn = gtk::Button::with_label("削除");
    delete_btn.set_tooltip_text(Some("この履歴ファイルを削除"));
    delete_btn.add_css_class("mm-danger");
    delete_btn.set_sensitive(false);
    bar.append(&delete_btn);
    dhead.append(&bar);

    let detail_meta = make_label("", "mm-muted mm-mono", true, true, false);
    dhead.append(&detail_meta);
    right.append(&dhead);

    let (tv_sc, tv) = make_doc_editor(false, 240, true);
    right.append(&tv_sc);
    paned.set_end_child(Some(&right));

    (
        paned.upcast(),
        HistoryWidgets {
            filter_entry,
            listbox,
            detail_title,
            detail_meta,
            diff_toggle,
            restore_btn,
            delete_btn,
            tv,
            items: RefCell::new(Vec::new()),
            selected: RefCell::new(None),
        },
    )
}

fn build_trash_page() -> (gtk::Widget, TrashWidgets) {
    let paned = make_master_detail(350);

    let toolbar = make_box(true, 7, "mm-list-toolbar");
    let filter_entry = gtk::SearchEntry::new();
    filter_entry.set_placeholder_text(Some("ゴミ箱のノートを検索…"));
    filter_entry.set_hexpand(true);
    filter_entry.add_css_class("mm-search-entry");
    toolbar.append(&filter_entry);

    let (sc, listbox) = make_item_listbox();
    paned.set_start_child(Some(&make_list_pane(290, &toolbar, &sc)));

    let right = make_box(true, 0, "mm-detail-pane");
    let dhead = make_box(true, 5, "mm-detail-header");
    let bar = make_box(false, 8, "");
    let detail_title = make_label("ファイルを選択してください", "mm-detail-title", false, false, true);
    detail_title.set_hexpand(true);
    detail_title.set_valign(gtk::Align::Center);
    bar.append(&detail_title);

    let restore_btn = gtk::Button::with_label("復元");
    restore_btn.set_tooltip_text(Some("元の共有ノートへ復元"));
    restore_btn.add_css_class("mm-primary");
    restore_btn.set_sensitive(false);
    bar.append(&restore_btn);

    let delete_btn = gtk::Button::with_label("完全に削除");
    delete_btn.add_css_class("mm-danger");
    delete_btn.set_sensitive(false);
    bar.append(&delete_btn);
    dhead.append(&bar);

    let detail_meta = make_label("", "mm-muted", true, true, false);
    dhead.append(&detail_meta);
    right.append(&dhead);

    let (tv_sc, tv) = make_doc_editor(false, 240, true);
    right.append(&tv_sc);
    paned.set_end_child(Some(&right));

    (
        paned.upcast(),
        TrashWidgets {
            filter_entry,
            listbox,
            detail_title,
            detail_meta,
            restore_btn,
            delete_btn,
            tv,
            items: RefCell::new(Vec::new()),
            selected: RefCell::new(None),
        },
    )
}

fn build_claude_page() -> (gtk::Widget, ClaudeWidgets) {
    let paned = make_master_detail(350);

    let toolbar = make_box(true, 7, "mm-list-toolbar");
    let srow = make_box(false, 6, "");
    let search_entry = gtk::SearchEntry::new();
    search_entry.set_placeholder_text(Some("Claude 記憶ファイルを検索…"));
    search_entry.set_hexpand(true);
    search_entry.add_css_class("mm-search-entry");
    srow.append(&search_entry);
    let new_btn = make_icon_compose_button("新規 Claude Code 記憶を作成");
    srow.append(&new_btn);
    toolbar.append(&srow);

    let project_dd = gtk::DropDown::from_strings(&["すべてのプロジェクト"]);
    project_dd.set_hexpand(true);
    project_dd.add_css_class("mm-filter-dd");
    toolbar.append(&project_dd);

    let (sc, listbox) = make_item_listbox();
    paned.set_start_child(Some(&make_list_pane(290, &toolbar, &sc)));

    let right = make_box(true, 0, "mm-detail-pane");
    let dhead = make_box(true, 5, "mm-detail-header");
    let dbar = make_box(false, 8, "");
    let detail_title = make_label("ファイルを選択してください", "mm-detail-title", false, false, true);
    detail_title.set_hexpand(true);
    detail_title.set_valign(gtk::Align::Center);
    dbar.append(&detail_title);

    let save_btn = gtk::Button::with_label("保存");
    save_btn.set_tooltip_text(Some("Markdown を直接保存（編集前は自動バックアップ） (Ctrl+S)"));
    save_btn.add_css_class("mm-primary");
    save_btn.set_sensitive(false);
    dbar.append(&save_btn);

    let copy_btn = gtk::Button::with_label("共有ノートへ");
    copy_btn.set_tooltip_text(Some("この内容を共有ノートへ複製/訂正"));
    copy_btn.add_css_class("mm-action");
    copy_btn.set_sensitive(false);
    dbar.append(&copy_btn);

    let delete_btn = gtk::Button::with_label("削除");
    delete_btn.set_tooltip_text(Some("削除（backups/ へ退避）"));
    delete_btn.add_css_class("mm-danger");
    delete_btn.set_sensitive(false);
    dbar.append(&delete_btn);
    dhead.append(&dbar);

    let detail_path = make_label("", "mm-muted mm-mono mm-row-id", true, true, false);
    dhead.append(&detail_path);
    right.append(&dhead);

    let (tv_sc, tv) = make_doc_editor(true, 240, true);
    right.append(&tv_sc);
    paned.set_end_child(Some(&right));

    (
        paned.upcast(),
        ClaudeWidgets {
            project_dd,
            search_entry,
            new_btn,
            listbox,
            detail_title,
            detail_path,
            save_btn,
            copy_btn,
            delete_btn,
            tv,
            items: RefCell::new(Vec::new()),
            selected: RefCell::new(None),
            project_slugs: RefCell::new(Vec::new()),
            reloading_dd: Cell::new(false),
        },
    )
}

fn build_codex_page() -> (gtk::Widget, CodexWidgets) {
    let paned = make_master_detail(360);

    let toolbar = make_box(true, 7, "mm-list-toolbar");
    let srow = make_box(false, 6, "");
    let search_entry = gtk::SearchEntry::new();
    search_entry.set_placeholder_text(Some("Codex の記憶を検索…"));
    search_entry.set_hexpand(true);
    search_entry.add_css_class("mm-search-entry");
    srow.append(&search_entry);
    let new_btn = make_icon_compose_button("新規 Codex 指示メモを作成");
    srow.append(&new_btn);
    toolbar.append(&srow);

    let mode_dd = gtk::DropDown::from_strings(&[
        "すべて (Markdown)",
        "要約・手引き",
        "指示メモ・スキル",
        "会話要約 (rollout)",
        "会話スレッド (SQLite)",
    ]);
    mode_dd.set_hexpand(true);
    mode_dd.add_css_class("mm-filter-dd");
    toolbar.append(&mode_dd);

    let (sc, listbox) = make_item_listbox();
    paned.set_start_child(Some(&make_list_pane(290, &toolbar, &sc)));

    let right = make_box(true, 0, "mm-detail-pane");
    let dhead = make_box(true, 5, "mm-detail-header");
    let bar = make_box(false, 8, "");
    let detail_title = make_label("項目を選択してください", "mm-detail-title", false, false, true);
    detail_title.set_hexpand(true);
    detail_title.set_valign(gtk::Align::Center);
    bar.append(&detail_title);

    let save_btn = gtk::Button::with_label("保存");
    save_btn.set_tooltip_text(Some("Markdown を直接保存 (Ctrl+S)"));
    save_btn.add_css_class("mm-primary");
    bar.append(&save_btn);

    let copy_btn = gtk::Button::with_label("共有ノートへ");
    copy_btn.set_tooltip_text(Some("この内容を共有ノートへ複製/訂正"));
    copy_btn.add_css_class("mm-action");
    bar.append(&copy_btn);
    dhead.append(&bar);

    let detail_path = make_label("", "mm-muted mm-mono mm-row-id", true, true, false);
    dhead.append(&detail_path);
    right.append(&dhead);

    let (tv_sc, tv) = make_doc_editor(true, 240, true);
    right.append(&tv_sc);
    paned.set_end_child(Some(&right));

    (
        paned.upcast(),
        CodexWidgets {
            mode_dd,
            search_entry,
            new_btn,
            listbox,
            detail_title,
            detail_path,
            save_btn,
            copy_btn,
            tv,
            rows: RefCell::new(Vec::new()),
            selected: RefCell::new(None),
        },
    )
}

fn build_opencode_page() -> (gtk::Widget, OpenCodeWidgets) {
    let paned = make_master_detail(350);

    let toolbar = make_box(true, 7, "mm-list-toolbar");
    let search_entry = gtk::SearchEntry::new();
    search_entry.set_placeholder_text(Some("OpenCode の会話を検索…"));
    search_entry.set_hexpand(true);
    search_entry.add_css_class("mm-search-entry");
    toolbar.append(&search_entry);

    let (sc, listbox) = make_item_listbox();
    paned.set_start_child(Some(&make_list_pane(290, &toolbar, &sc)));

    let right = make_box(true, 0, "mm-detail-pane");
    let dhead = make_box(true, 5, "mm-detail-header");
    let bar = make_box(false, 8, "");
    let detail_title = make_label("会話を選択してください", "mm-detail-title", false, false, true);
    detail_title.set_hexpand(true);
    detail_title.set_valign(gtk::Align::Center);
    bar.append(&detail_title);

    let full_toggle = gtk::ToggleButton::with_label("全ステップ履歴");
    full_toggle.add_css_class("mm-action");
    bar.append(&full_toggle);

    let copy_btn = gtk::Button::with_label("共有ノート作成");
    copy_btn.set_tooltip_text(Some("この内容から共有ノートを作成"));
    copy_btn.add_css_class("mm-primary");
    copy_btn.set_sensitive(false);
    bar.append(&copy_btn);
    dhead.append(&bar);

    let detail_meta = make_label("", "mm-muted mm-mono", true, true, false);
    dhead.append(&detail_meta);
    right.append(&dhead);

    let (tv_sc, tv) = make_doc_editor(false, 240, true);
    right.append(&tv_sc);
    paned.set_end_child(Some(&right));

    (
        paned.upcast(),
        OpenCodeWidgets {
            search_entry,
            listbox,
            detail_title,
            detail_meta,
            full_toggle,
            copy_btn,
            tv,
            hits: RefCell::new(Vec::new()),
            selected: RefCell::new(None),
        },
    )
}

fn build_antigravity_page() -> (gtk::Widget, AgyWidgets) {
    let paned = make_master_detail(360);

    let toolbar = make_box(true, 7, "mm-list-toolbar");
    let search_entry = gtk::SearchEntry::new();
    search_entry.set_placeholder_text(Some("Antigravity の記憶を検索…"));
    search_entry.set_hexpand(true);
    search_entry.add_css_class("mm-search-entry");
    toolbar.append(&search_entry);

    let mode_dd = gtk::DropDown::from_strings(&[
        "すべて",
        "会話記録",
        "成果物 (brain)",
        "知識 (knowledge)",
    ]);
    mode_dd.set_hexpand(true);
    mode_dd.add_css_class("mm-filter-dd");
    toolbar.append(&mode_dd);

    let (sc, listbox) = make_item_listbox();
    paned.set_start_child(Some(&make_list_pane(290, &toolbar, &sc)));

    let right = make_box(true, 0, "mm-detail-pane");
    let dhead = make_box(true, 5, "mm-detail-header");
    let bar = make_box(false, 8, "");
    let detail_title = make_label("項目を選択してください", "mm-detail-title", false, false, true);
    detail_title.set_hexpand(true);
    detail_title.set_valign(gtk::Align::Center);
    bar.append(&detail_title);

    let save_btn = gtk::Button::with_label("保存");
    save_btn.set_tooltip_text(Some("Markdown を直接保存 (Ctrl+S)"));
    save_btn.add_css_class("mm-primary");
    save_btn.set_visible(false);
    bar.append(&save_btn);

    let full_toggle = gtk::ToggleButton::with_label("transcript 全文");
    full_toggle.add_css_class("mm-action");
    full_toggle.set_visible(false);
    bar.append(&full_toggle);

    let copy_btn = gtk::Button::with_label("共有ノートへ");
    copy_btn.set_tooltip_text(Some("共有ノートを作成/訂正"));
    copy_btn.add_css_class("mm-action");
    bar.append(&copy_btn);
    dhead.append(&bar);

    let detail_meta = make_label("", "mm-muted mm-mono", true, true, false);
    dhead.append(&detail_meta);
    right.append(&dhead);

    let (tv_sc, tv) = make_doc_editor(false, 240, true);
    right.append(&tv_sc);
    paned.set_end_child(Some(&right));

    (
        paned.upcast(),
        AgyWidgets {
            mode_dd,
            search_entry,
            listbox,
            detail_title,
            detail_meta,
            save_btn,
            full_toggle,
            copy_btn,
            tv,
            rows: RefCell::new(Vec::new()),
            selected: RefCell::new(None),
        },
    )
}

fn build_config_page(store: &MemoryStore) -> (gtk::Widget, ConfigWidgets) {
    let sc = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .build();
    sc.add_css_class("mm-settings-scroll");

    let clamp = adw::Clamp::builder()
        .maximum_size(920)
        .tightening_threshold(620)
        .build();
    let page = make_box(true, 20, "mm-settings-page");
    clamp.set_child(Some(&page));
    sc.set_child(Some(&clamp));

    // Section 1: 共有対象のツール
    let sec1 = make_box(true, 8, "");
    let sec1_hdr = make_settings_section_header("共有対象のツール");
    let reset_btn = gtk::Button::with_label("すべて共有に戻す");
    reset_btn.add_css_class("mm-action");
    sec1_hdr.append(&reset_btn);
    let save_btn = gtk::Button::with_label("保存して索引を更新");
    save_btn.add_css_class("mm-primary");
    sec1_hdr.append(&save_btn);
    sec1.append(&sec1_hdr);

    let grp = make_box(true, 0, "mm-settings-group");
    let mut source_switches = Vec::new();
    for src in SOURCE_ORDER {
        let row = make_box(false, 10, "mm-settings-row");
        let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        dot.add_css_class("mm-dot");
        dot.add_css_class(src);
        dot.set_valign(gtk::Align::Center);
        row.append(&dot);

        let left = make_box(true, 1, "");
        left.set_hexpand(true);
        left.set_valign(gtk::Align::Center);
        left.append(&make_label(
            source_label(src),
            "mm-settings-row-title",
            false,
            false,
            false,
        ));
        left.append(&make_label(src, "mm-muted mm-mono", false, false, false));
        row.append(&left);

        let sw = gtk::Switch::builder()
            .active(true)
            .valign(gtk::Align::Center)
            .build();
        row.append(&sw);
        grp.append(&row);
        source_switches.push((src, sw));
    }
    sec1.append(&grp);

    let status_label = make_label("", "mm-settings-caption mm-mono", true, true, false);
    sec1.append(&status_label);
    sec1.append(&make_label(
        "オフにしたツールの記憶は索引 (index.sqlite) から除外され、他のエージェントの検索対象から外れます。",
        "mm-settings-caption",
        true,
        false,
        false,
    ));
    page.append(&sec1);

    // Section 2: 除外するプロジェクト
    let sec2 = make_box(true, 8, "");
    sec2.append(&make_settings_section_header(
        "除外するプロジェクト（絶対パス・1行に1つ）",
    ));
    let (proj_sc, projects_tv) = make_doc_editor(true, 96, false);
    sec2.append(&proj_sc);
    page.append(&sec2);

    // Section 2.3: GitHub 連携 (専用画面への案内カード)
    let sec_gh = make_box(true, 8, "");
    sec_gh.append(&make_settings_section_header("GitHub 自動バックアップ"));
    let gh_grp = make_box(true, 0, "mm-settings-group");
    let gh_row = make_box(false, 12, "mm-settings-row");
    let gh_left = make_box(true, 3, "");
    gh_left.set_hexpand(true);
    gh_left.set_valign(gtk::Align::Center);
    let gh_title_row = make_box(false, 8, "");
    gh_title_row.append(&make_label(
        "GitHub 連携・自動バックアップ設定",
        "mm-settings-row-title",
        false,
        false,
        false,
    ));
    let gh_link_badge = make_label("未設定", "mm-badge", false, false, false);
    gh_title_row.append(&gh_link_badge);
    gh_left.append(&gh_title_row);
    let gh_link_summary = make_label(
        "専用の「GitHub 連携」画面で、ガイドに沿ってログイン・リポジトリ設定・復元を行えます。",
        "mm-muted",
        true,
        false,
        false,
    );
    gh_left.append(&gh_link_summary);
    gh_row.append(&gh_left);
    let gh_open_page_btn = gtk::Button::with_label("GitHub 連携画面を開く");
    gh_open_page_btn.add_css_class("mm-primary");
    gh_open_page_btn.set_valign(gtk::Align::Center);
    gh_row.append(&gh_open_page_btn);
    gh_grp.append(&gh_row);
    sec_gh.append(&gh_grp);
    page.append(&sec_gh);

    // Section 2.4: 保存先・読み込み設定 (専用画面への案内カード)
    let sec_st = make_box(true, 8, "");
    sec_st.append(&make_settings_section_header("保存ディレクトリ・外部記憶読み込み"));
    let st_grp = make_box(true, 0, "mm-settings-group");
    let st_row = make_box(false, 12, "mm-settings-row");
    let st_left = make_box(true, 3, "");
    st_left.set_hexpand(true);
    st_left.set_valign(gtk::Align::Center);
    let st_title_row = make_box(false, 8, "");
    st_title_row.append(&make_label(
        "保存先ディレクトリ変更・AI 記憶の読み込み",
        "mm-settings-row-title",
        false,
        false,
        false,
    ));
    let storage_link_badge = make_label("既定", "mm-badge", false, false, false);
    st_title_row.append(&storage_link_badge);
    st_left.append(&st_title_row);
    let storage_link_summary = make_label(
        "保存ディレクトリの移行、既存 AI 記憶の一括取込、外部フォルダの登録を行えます。",
        "mm-muted",
        true,
        false,
        false,
    );
    st_left.append(&storage_link_summary);
    st_row.append(&st_left);
    let storage_open_page_btn = gtk::Button::with_label("保存先・読み込み画面を開く");
    storage_open_page_btn.add_css_class("mm-action");
    storage_open_page_btn.set_valign(gtk::Align::Center);
    st_row.append(&storage_open_page_btn);
    st_grp.append(&st_row);
    sec_st.append(&st_grp);
    page.append(&sec_st);

    // Section 2.5: エクスポート / インポート
    let sec_io = make_box(true, 8, "");
    sec_io.append(&make_settings_section_header(
        "記憶データのエクスポート / インポート",
    ));
    let io_grp = make_box(true, 0, "mm-settings-group");

    let exp_row = make_box(false, 12, "mm-settings-row");
    let exp_left = make_box(true, 2, "");
    exp_left.set_hexpand(true);
    exp_left.set_valign(gtk::Align::Center);
    exp_left.append(&make_label(
        "共有記憶をファイルへエクスポート",
        "mm-settings-row-title",
        false,
        false,
        false,
    ));
    let export_summary_label = make_label(
        "共有ノート・変更履歴・ゴミ箱・除外設定を JSON ファイルへ書き出します",
        "mm-muted",
        true,
        false,
        false,
    );
    exp_left.append(&export_summary_label);
    exp_row.append(&exp_left);
    let export_btn = gtk::Button::with_label("エクスポート…");
    export_btn.add_css_class("mm-primary");
    export_btn.set_valign(gtk::Align::Center);
    exp_row.append(&export_btn);
    io_grp.append(&exp_row);

    let imp_row = make_box(false, 12, "mm-settings-row");
    let imp_left = make_box(true, 2, "");
    imp_left.set_hexpand(true);
    imp_left.set_valign(gtk::Align::Center);
    imp_left.append(&make_label(
        "エクスポートした記憶データをインポート",
        "mm-settings-row-title",
        false,
        false,
        false,
    ));
    imp_left.append(&make_label(
        "エクスポート JSON を読み込み、共有ノート・変更履歴・ゴミ箱・除外設定を取り込みます（重複処理を選択可能）",
        "mm-muted",
        true,
        false,
        false,
    ));
    imp_row.append(&imp_left);
    let import_btn = gtk::Button::with_label("インポート…");
    import_btn.add_css_class("mm-action");
    import_btn.set_valign(gtk::Align::Center);
    imp_row.append(&import_btn);
    io_grp.append(&imp_row);

    sec_io.append(&io_grp);
    sec_io.append(&make_label(
        "共有記憶データディレクトリ（notes / history / trash / config.json）を対象とし、出力ファイルは権限 0600 で保存されます。インポート時は秘密情報・整合性を検証したうえで検索索引を自動更新します。",
        "mm-settings-caption",
        true,
        false,
        false,
    ));
    page.append(&sec_io);

    // Section 3: バックアップ
    let sec3 = make_box(true, 8, "");
    sec3.set_vexpand(true);
    sec3.append(&make_settings_section_header("バックアップ (backups/)"));
    let backups_path_label = make_label(
        &format!(
            "所在地: {}（install が書き換えた各ツールの設定や Markdown 編集前の写し）",
            store.paths().backups().display()
        ),
        "mm-settings-caption mm-mono",
        true,
        true,
        false,
    );
    sec3.append(&backups_path_label);

    let split_card = make_box(true, 0, "mm-backup-split-card");
    let paned = make_master_detail(340);
    paned.set_size_request(-1, 340);

    let (b_left, backup_listbox) = make_item_listbox();
    let b_left_pane = make_box(true, 0, "mm-list-pane");
    b_left_pane.set_size_request(260, -1);
    b_left_pane.append(&b_left);
    paned.set_start_child(Some(&b_left_pane));

    let b_right = make_box(true, 0, "mm-detail-pane");
    let b_head = make_box(true, 5, "mm-detail-header");
    let b_bar = make_box(false, 8, "");
    let backup_title =
        make_label("バックアップを選択してください", "mm-detail-title", false, false, true);
    backup_title.set_hexpand(true);
    backup_title.set_valign(gtk::Align::Center);
    b_bar.append(&backup_title);

    let backup_diff_toggle = gtk::ToggleButton::with_label("差分");
    backup_diff_toggle.set_tooltip_text(Some("現在のファイルとの差分 (Diff) を表示"));
    backup_diff_toggle.add_css_class("mm-action");
    b_bar.append(&backup_diff_toggle);

    let backup_restore_btn = gtk::Button::with_label("復元");
    backup_restore_btn.set_tooltip_text(Some("このバックアップを元の場所へ復元"));
    backup_restore_btn.add_css_class("mm-primary");
    backup_restore_btn.set_sensitive(false);
    b_bar.append(&backup_restore_btn);
    b_head.append(&b_bar);

    let backup_meta = make_label("", "mm-muted mm-mono", true, true, false);
    b_head.append(&backup_meta);
    b_right.append(&b_head);

    let (b_tv_sc, backup_tv) = make_doc_editor(false, 220, true);
    b_right.append(&b_tv_sc);
    paned.set_end_child(Some(&b_right));
    split_card.append(&paned);
    sec3.append(&split_card);
    page.append(&sec3);

    (
        sc.upcast(),
        ConfigWidgets {
            status_label,
            save_btn,
            reset_btn,
            source_switches,
            projects_tv,
            gh_link_badge,
            gh_link_summary,
            gh_open_page_btn,
            storage_link_badge,
            storage_link_summary,
            storage_open_page_btn,
            export_summary_label,
            export_btn,
            import_btn,
            backups_path_label,
            backup_listbox,
            backup_title,
            backup_meta,
            backup_diff_toggle,
            backup_restore_btn,
            backup_tv,
            backups: RefCell::new(Vec::new()),
            selected_backup: RefCell::new(None),
        },
    )
}

fn build_index_page(store: &MemoryStore) -> (gtk::Widget, IndexWidgets) {
    let sc = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .build();
    sc.add_css_class("mm-settings-scroll");

    let clamp = adw::Clamp::builder()
        .maximum_size(920)
        .tightening_threshold(620)
        .build();
    let page = make_box(true, 20, "mm-settings-page");
    clamp.set_child(Some(&page));
    sc.set_child(Some(&clamp));

    // Section 1: 検索索引
    let sec1 = make_box(true, 8, "");
    let sec1_hdr = make_settings_section_header("検索索引 (SQLite FTS5)");
    let btn_refresh = gtk::Button::with_label("差分更新");
    btn_refresh.add_css_class("mm-action");
    sec1_hdr.append(&btn_refresh);
    let btn_force = gtk::Button::with_label("強制再構築");
    btn_force.add_css_class("mm-primary");
    sec1_hdr.append(&btn_force);
    let btn_recreate = gtk::Button::with_label("再生成");
    btn_recreate.set_tooltip_text(Some("index.sqlite を削除してゼロから再生成"));
    btn_recreate.add_css_class("mm-danger");
    sec1_hdr.append(&btn_recreate);
    sec1.append(&sec1_hdr);

    let tiles = make_box(false, 10, "");
    tiles.set_homogeneous(true);
    let (t1, metric_total, metric_size) = make_metric_tile("総記憶数");
    let (t2, metric_notes, metric_hist_trash) = make_metric_tile("共有ノート");
    let (t3, metric_recall, metric_recall_sub) = make_metric_tile("自動想起");
    let (t4, metric_updated, _) = make_metric_tile("最終更新");
    tiles.append(&t1);
    tiles.append(&t2);
    tiles.append(&t3);
    tiles.append(&t4);
    sec1.append(&tiles);

    sec1.append(&make_label(
        &format!("所在地: {}", store.paths().index_db().display()),
        "mm-settings-caption mm-mono",
        true,
        true,
        false,
    ));
    page.append(&sec1);

    // Section 2: 各ツールの接続状態
    let sec2 = make_box(true, 8, "");
    let sec2_hdr = make_settings_section_header("各ツールの接続状態 (doctor / install)");
    let nohooks_btn = gtk::Button::with_label("フックなしで接続");
    nohooks_btn.add_css_class("mm-action");
    sec2_hdr.append(&nohooks_btn);
    let hooks_btn = gtk::Button::with_label("フック付きで更新");
    hooks_btn.add_css_class("mm-primary");
    sec2_hdr.append(&hooks_btn);
    sec2.append(&sec2_hdr);

    let doc_grp = make_box(true, 0, "mm-settings-group");
    let doctor_box = make_box(true, 0, "");
    doc_grp.append(&doctor_box);
    sec2.append(&doc_grp);
    page.append(&sec2);

    // Section 3: 自動想起ログ
    let sec3 = make_box(true, 8, "");
    let sec3_hdr = make_settings_section_header("自動想起ログ (recall.log)");
    let recall_only_injected = gtk::CheckButton::with_label("注入ありのみ");
    sec3_hdr.append(&recall_only_injected);
    let clear_rec_btn = gtk::Button::with_label("クリア");
    clear_rec_btn.set_tooltip_text(Some("recall.log をクリア"));
    clear_rec_btn.add_css_class("mm-danger");
    sec3_hdr.append(&clear_rec_btn);
    sec3.append(&sec3_hdr);

    let rec_grp = make_box(true, 0, "mm-settings-group");
    let recall_listbox = gtk::ListBox::new();
    recall_listbox.set_selection_mode(gtk::SelectionMode::None);
    recall_listbox.add_css_class("mm-recall-list");
    rec_grp.append(&recall_listbox);
    sec3.append(&rec_grp);

    sec3.append(&make_label(
        &format!(
            "所在地: {}（時刻・エージェント・注入した記憶 ID と一致度）",
            store.paths().state().join("recall.log").display()
        ),
        "mm-settings-caption mm-mono",
        true,
        true,
        false,
    ));
    page.append(&sec3);

    (
        sc.upcast(),
        IndexWidgets {
            metric_total,
            metric_size,
            metric_notes,
            metric_hist_trash,
            metric_recall,
            metric_recall_sub,
            metric_updated,
            btn_refresh,
            btn_force,
            btn_recreate,
            hooks_btn,
            nohooks_btn,
            clear_rec_btn,
            doctor_box,
            recall_only_injected,
            recall_listbox,
        },
    )
}

// ---- Signal Wiring ----

fn connect_all_signals(
    st: &Rc<AppState>,
    new_note_btn: &gtk::Button,
    refresh_btn: &gtk::Button,
    export_toolbar_btn: &gtk::Button,
    import_toolbar_btn: &gtk::Button,
) {
    // Sidebar navigation
    {
        let s = st.clone();
        st.sidebar_list.connect_row_selected(move |_, row| {
            if s.syncing_nav.get() {
                return;
            }
            let Some(r) = row else { return };
            let idx = r.index();
            if idx < 0 {
                return;
            }
            if let Some(&pid) = s.nav_row_order.get(idx as usize) {
                s.activate_page(pid);
            }
        });
    }
    {
        let s = st.clone();
        st.sidebar_status_btn.connect_clicked(move |_| {
            s.switch_to_page("index");
        });
    }

    // Header actions
    {
        let s = st.clone();
        new_note_btn.connect_clicked(move |_| {
            s.open_new_shared_note("", "/etc/nixos", "", "", "");
        });
    }
    {
        let s = st.clone();
        refresh_btn.connect_clicked(move |_| {
            match s.store.refresh_index(false) {
                Ok((_, total)) => s.toast(&format!("索引を更新しました（全 {total} 件）")),
                Err(e) => s.toast(&format!("更新エラー: {e}")),
            }
            let cur = s
                .stack
                .visible_child_name()
                .map(|g| g.to_string())
                .unwrap_or_else(|| "search".into());
            s.graph.dirty.set(true);
            s.activate_page(&cur);
        });
    }
    {
        let s = st.clone();
        export_toolbar_btn.connect_clicked(move |_| {
            s.open_export_dialog();
        });
    }
    {
        let s = st.clone();
        import_toolbar_btn.connect_clicked(move |_| {
            s.open_import_dialog();
        });
    }

    // Search page signals
    {
        let s = st.clone();
        st.search
            .entry
            .connect_search_changed(move |_| s.load_search_results(false));
    }
    {
        let s = st.clone();
        st.search
            .source_dd
            .connect_selected_notify(move |_| s.load_search_results(false));
    }
    {
        let s = st.clone();
        st.search
            .kind_dd
            .connect_selected_notify(move |_| s.load_search_results(false));
    }
    {
        let s = st.clone();
        st.search
            .listbox
            .connect_row_selected(move |_, row| s.on_search_row_selected(row));
    }
    {
        let s = st.clone();
        st.search.save_md_btn.connect_clicked(move |_| {
            let doc = s.search.current_doc.borrow().clone();
            let Some(d) = doc else { return };
            let text = get_textview_text(&s.search.detail_tv);
            match s.store.save_markdown_file(Path::new(&d.path), &text) {
                Ok(p) => {
                    let fname = p.file_name().and_then(|x| x.to_str()).unwrap_or("");
                    s.toast(&format!("保存しました: {fname}"));
                    s.graph.dirty.set(true);
                    s.load_search_results(false);
                }
                Err(e) => s.show_error("保存エラー", &e.to_string()),
            }
        });
    }
    {
        let s = st.clone();
        st.search.open_shared_btn.connect_clicked(move |_| {
            let doc = s.search.current_doc.borrow().clone();
            let Some(d) = doc else { return };
            let stem = d.id.strip_prefix("shared:").unwrap_or(&d.id);
            s.switch_to_page("shared");
            s.select_shared_note_by_stem(stem);
        });
    }
    {
        let s = st.clone();
        st.search.full_session_btn.connect_clicked(move |_| {
            let doc = s.search.current_doc.borrow().clone();
            let Some(d) = doc else { return };
            let full = s.store.get_full_session_transcript(&d.id);
            set_textview_text(&s.search.detail_tv, &full);
            s.toast("会話の全メッセージ履歴を読み込みました");
        });
    }
    {
        let s = st.clone();
        st.search.graph_btn.connect_clicked(move |_| {
            let doc = s.search.current_doc.borrow().clone();
            let Some(d) = doc else { return };
            s.open_doc_in_graph(&d.id);
        });
    }
    {
        let s = st.clone();
        st.search.correct_btn.connect_clicked(move |_| {
            let doc = s.search.current_doc.borrow().clone();
            let Some(d) = doc else { return };
            s.open_correction_for_doc(&d);
        });
    }

    // Shared page signals
    {
        let s = st.clone();
        st.shared
            .import_btn
            .connect_clicked(move |_| s.open_agent_import_dialog(None));
    }
    {
        let s = st.clone();
        st.shared
            .new_btn
            .connect_clicked(move |_| s.reset_shared_editor("", "/etc/nixos", "", "", ""));
    }
    {
        let s = st.clone();
        st.shared.save_btn.connect_clicked(move |_| {
            let text = get_textview_text(&s.shared.body_tv);
            let orig = s.shared.selected_stem.borrow().clone();
            let res = if s.shared.raw_toggle.is_active() {
                let fb = s.shared.name_entry.text();
                s.store
                    .save_shared_note_raw(&text, fb.as_str(), orig.as_deref())
            } else {
                let tidx = s.shared.type_dd.selected() as usize;
                let ntype = NOTE_TYPES.get(tidx).copied().unwrap_or("project");
                let corrects: Vec<String> = s
                    .shared
                    .corrects_entry
                    .text()
                    .split(',')
                    .map(|c| c.trim().to_string())
                    .filter(|c| !c.is_empty())
                    .collect();
                let ag_raw = s.shared.agent_entry.text();
                let ag = if ag_raw.trim().is_empty() {
                    "user"
                } else {
                    ag_raw.as_str()
                };
                s.store.save_shared_note(
                    s.shared.name_entry.text().as_str(),
                    s.shared.desc_entry.text().as_str(),
                    &text,
                    ntype,
                    s.shared.project_entry.text().as_str(),
                    ag,
                    &corrects,
                    orig.as_deref(),
                )
            };
            match res {
                Ok(saved) => {
                    *s.shared.selected_stem.borrow_mut() = Some(saved.name.clone());
                    s.graph.dirty.set(true);
                    s.load_shared_notes();
                    s.select_shared_note_by_stem(&saved.name);
                    let word = if saved.created {
                        "新規作成"
                    } else {
                        "上書き保存（旧版を history/ に退避）"
                    };
                    s.toast(&format!("共有ノートを{word}しました: {}", saved.id));
                }
                Err(e) => s.show_error("共有ノートの保存エラー", &e.to_string()),
            }
        });
    }
    {
        let s = st.clone();
        st.shared
            .filter_entry
            .connect_search_changed(move |_| s.load_shared_notes());
    }
    {
        let s = st.clone();
        st.shared
            .listbox
            .connect_row_selected(move |_, row| s.on_shared_row_selected(row));
    }
    {
        let s = st.clone();
        st.shared.raw_toggle.connect_toggled(move |btn| {
            let is_raw = btn.is_active();
            s.shared.inspector.set_visible(!is_raw);
            let stem_opt = s.shared.selected_stem.borrow().clone();
            if let Some(stem) = stem_opt {
                if let Some(it) = s.shared.items.borrow().iter().find(|x| x.stem == stem) {
                    set_textview_text(
                        &s.shared.body_tv,
                        if is_raw { &it.raw_text } else { &it.body },
                    );
                }
            }
        });
    }
    {
        let s = st.clone();
        st.shared.view_hist_btn.connect_clicked(move |_| {
            let stem = s.shared.selected_stem.borrow().clone().unwrap_or_default();
            s.switch_to_page("history");
            s.history.filter_entry.set_text(&stem);
        });
    }
    {
        let s = st.clone();
        st.shared.graph_btn.connect_clicked(move |_| {
            if let Some(stem) = s.shared.selected_stem.borrow().clone() {
                s.open_doc_in_graph(&format!("shared:{stem}"));
            }
        });
    }
    {
        let s = st.clone();
        st.shared.forget_btn.connect_clicked(move |_| {
            let Some(stem) = s.shared.selected_stem.borrow().clone() else {
                return;
            };
            let dlg = adw::AlertDialog::new(
                Some(&format!("共有ノート「{stem}」をゴミ箱へ移動しますか？")),
                Some(&format!(
                    "取り消したノートは {} に移動し、いつでも復元できます。",
                    s.store.paths().trash().display()
                )),
            );
            let reason_entry = gtk::Entry::new();
            reason_entry.set_placeholder_text(Some("取り消しの理由（必須）"));
            reason_entry.set_text("内容の整理・不要になったため");
            dlg.set_extra_child(Some(&reason_entry));
            dlg.add_response("cancel", "キャンセル");
            dlg.add_response("forget", "ゴミ箱へ移動");
            dlg.set_response_appearance("forget", adw::ResponseAppearance::Destructive);
            let s2 = s.clone();
            let stem2 = stem.clone();
            dlg.connect_response(None, move |_, resp| {
                if resp == "forget" {
                    let r = reason_entry.text();
                    let reason = if r.trim().is_empty() {
                        "不要になったため"
                    } else {
                        r.trim()
                    };
                    match s2.store.forget_shared_note(&stem2, reason, "user") {
                        Ok(_) => {
                            s2.toast(&format!("ゴミ箱へ移動しました: shared:{stem2}"));
                            s2.graph.dirty.set(true);
                            s2.reset_shared_editor("", "/etc/nixos", "", "", "");
                            s2.load_shared_notes();
                        }
                        Err(e) => s2.show_error("ゴミ箱移動エラー", &e.to_string()),
                    }
                }
            });
            dlg.present(Some(&s.window));
        });
    }

    // History signals
    {
        let s = st.clone();
        st.history
            .filter_entry
            .connect_search_changed(move |_| s.load_history_list());
    }
    {
        let s = st.clone();
        st.history
            .diff_toggle
            .connect_toggled(move |_| s.refresh_history_detail());
    }
    {
        let s = st.clone();
        st.history.listbox.connect_row_selected(move |_, row| {
            let Some(r) = row else { return };
            let idx = r.index();
            if idx < 0 {
                return;
            }
            let item = s.history.items.borrow().get(idx as usize).cloned();
            if let Some(it) = item {
                s.history
                    .detail_title
                    .set_text(&format!("{} ({})", it.name, it.filename));
                s.history.detail_meta.set_text(&format!(
                    "保存日時: {}  ·  編集者: {}  ·  {}  ·  現在版: {}",
                    format_timestamp(it.timestamp),
                    it.agent,
                    format_bytes(it.size),
                    if it.has_current { "あり" } else { "なし" }
                ));
                s.history.restore_btn.set_sensitive(true);
                s.history.delete_btn.set_sensitive(true);
                *s.history.selected.borrow_mut() = Some(it);
                s.refresh_history_detail();
            }
        });
    }
    {
        let s = st.clone();
        st.history.restore_btn.connect_clicked(move |_| {
            let Some(it) = s.history.selected.borrow().clone() else {
                return;
            };
            match s.store.restore_from_history(Path::new(&it.path)) {
                Ok(res) => {
                    s.toast(&format!("履歴から復元しました: {}", res.id));
                    s.graph.dirty.set(true);
                    s.load_history_list();
                }
                Err(e) => s.show_error("復元エラー", &e.to_string()),
            }
        });
    }
    {
        let s = st.clone();
        st.history.delete_btn.connect_clicked(move |_| {
            let Some(it) = s.history.selected.borrow().clone() else {
                return;
            };
            match s.store.delete_history_file(Path::new(&it.path)) {
                Ok(()) => {
                    s.toast(&format!("履歴を削除しました: {}", it.filename));
                    s.load_history_list();
                }
                Err(e) => s.show_error("削除エラー", &e.to_string()),
            }
        });
    }

    // Trash signals
    {
        let s = st.clone();
        st.trash
            .filter_entry
            .connect_search_changed(move |_| s.load_trash_list());
    }
    {
        let s = st.clone();
        st.trash.listbox.connect_row_selected(move |_, row| {
            let Some(r) = row else { return };
            let idx = r.index();
            if idx < 0 {
                return;
            }
            let item = s.trash.items.borrow().get(idx as usize).cloned();
            if let Some(it) = item {
                s.trash
                    .detail_title
                    .set_text(&format!("{} ({})", it.name, it.filename));
                s.trash.detail_meta.set_text(&format!(
                    "削除者: {}  ·  日時: {}  ·  理由: {}",
                    it.forgotten_by,
                    format_timestamp(it.timestamp),
                    if it.forgotten_reason.is_empty() {
                        "—"
                    } else {
                        &it.forgotten_reason
                    }
                ));
                s.trash.restore_btn.set_sensitive(true);
                s.trash.delete_btn.set_sensitive(true);
                set_textview_text(&s.trash.tv, &it.raw_text);
                *s.trash.selected.borrow_mut() = Some(it);
            }
        });
    }
    {
        let s = st.clone();
        st.trash.restore_btn.connect_clicked(move |_| {
            let Some(it) = s.trash.selected.borrow().clone() else {
                return;
            };
            match s.store.restore_from_trash(Path::new(&it.path)) {
                Ok(res) => {
                    s.toast(&format!("ゴミ箱から復元しました: {}", res.id));
                    s.graph.dirty.set(true);
                    s.load_trash_list();
                }
                Err(e) => s.show_error("復元エラー", &e.to_string()),
            }
        });
    }
    {
        let s = st.clone();
        st.trash.delete_btn.connect_clicked(move |_| {
            let Some(it) = s.trash.selected.borrow().clone() else {
                return;
            };
            match s.store.delete_trash_file(Path::new(&it.path)) {
                Ok(()) => {
                    s.toast(&format!("ゴミ箱から完全削除しました: {}", it.filename));
                    s.load_trash_list();
                }
                Err(e) => s.show_error("削除エラー", &e.to_string()),
            }
        });
    }

    // Claude signals
    {
        let s = st.clone();
        st.claude.project_dd.connect_selected_notify(move |_| {
            if !s.claude.reloading_dd.get() {
                s.load_claude_files(false);
            }
        });
    }
    {
        let s = st.clone();
        st.claude
            .search_entry
            .connect_search_changed(move |_| s.load_claude_files(false));
    }
    {
        let s = st.clone();
        st.claude.listbox.connect_row_selected(move |_, row| {
            let Some(r) = row else { return };
            let idx = r.index();
            if idx < 0 {
                return;
            }
            let item = s.claude.items.borrow().get(idx as usize).cloned();
            if let Some(it) = item {
                s.claude
                    .detail_title
                    .set_text(&format!("[{}] {}", it.project, it.title));
                s.claude.detail_path.set_text(&it.path);
                s.claude.save_btn.set_sensitive(true);
                s.claude.copy_btn.set_sensitive(true);
                s.claude.delete_btn.set_sensitive(true);
                set_textview_text(&s.claude.tv, &it.raw_text);
                *s.claude.selected.borrow_mut() = Some(it);
            }
        });
    }
    {
        let s = st.clone();
        st.claude.save_btn.connect_clicked(move |_| {
            let Some(it) = s.claude.selected.borrow().clone() else {
                return;
            };
            let txt = get_textview_text(&s.claude.tv);
            match s.store.save_markdown_file(Path::new(&it.path), &txt) {
                Ok(_) => {
                    s.toast(&format!("保存しました: {}", it.filename));
                    s.graph.dirty.set(true);
                    s.load_claude_files(false);
                }
                Err(e) => s.show_error("Claude 記憶保存エラー", &e.to_string()),
            }
        });
    }
    {
        let s = st.clone();
        st.claude.copy_btn.connect_clicked(move |_| {
            let Some(it) = s.claude.selected.borrow().clone() else {
                return;
            };
            let stem = it.filename.strip_suffix(".md").unwrap_or(&it.filename);
            s.open_new_shared_note(
                &format!("claude:{}/{stem}", it.project),
                "/etc/nixos",
                &format!("claude-{stem}"),
                &format!("Claude Code ({}) からの複製", it.filename),
                &it.raw_text,
            );
        });
    }
    {
        let s = st.clone();
        st.claude.delete_btn.connect_clicked(move |_| {
            let Some(it) = s.claude.selected.borrow().clone() else {
                return;
            };
            match s.store.delete_markdown_file(Path::new(&it.path)) {
                Ok(()) => {
                    s.toast(&format!("削除しました（backups/ へ退避）: {}", it.filename));
                    s.graph.dirty.set(true);
                    s.load_claude_files(false);
                }
                Err(e) => s.show_error("削除エラー", &e.to_string()),
            }
        });
    }
    {
        let s = st.clone();
        st.claude.new_btn.connect_clicked(move |_| {
            let dlg = adw::AlertDialog::new(Some("新規 Claude Code 記憶を作成"), None);
            let bx = make_box(true, 8, "");
            let slug_e = gtk::Entry::new();
            slug_e.set_placeholder_text(Some("プロジェクト slug (例: -etc-nixos)"));
            slug_e.set_text("-etc-nixos");
            let name_e = gtk::Entry::new();
            name_e.set_placeholder_text(Some("ファイル識別名 (例: nixos-tips)"));
            let desc_e = gtk::Entry::new();
            desc_e.set_placeholder_text(Some("1行説明 (description)"));
            let idx_chk = gtk::CheckButton::with_label("MEMORY.md (目次) にリンク行を自動追記する");
            idx_chk.set_active(true);
            bx.append(&slug_e);
            bx.append(&name_e);
            bx.append(&desc_e);
            bx.append(&idx_chk);
            dlg.set_extra_child(Some(&bx));
            dlg.add_response("cancel", "キャンセル");
            dlg.add_response("create", "作成");
            let s2 = s.clone();
            dlg.connect_response(None, move |_, resp| {
                if resp == "create" {
                    let nm = name_e.text().trim().to_string();
                    let dc = desc_e.text().trim().to_string();
                    let sl = slug_e.text().trim().to_string();
                    if nm.is_empty() || sl.is_empty() {
                        return;
                    }
                    match s2.store.save_claude_file(
                        &sl,
                        &format!("{nm}.md"),
                        None,
                        &nm,
                        if dc.is_empty() { &nm } else { &dc },
                        "project",
                        &format!("# {nm}\n\n（ここに内容を記述）\n"),
                        idx_chk.is_active(),
                    ) {
                        Ok(p) => {
                            let fnm = p.file_name().and_then(|x| x.to_str()).unwrap_or("");
                            s2.toast(&format!("作成しました: {fnm}"));
                            s2.graph.dirty.set(true);
                            s2.load_claude_files(true);
                        }
                        Err(e) => s2.show_error("Claude 記憶作成エラー", &e.to_string()),
                    }
                }
            });
            dlg.present(Some(&s.window));
        });
    }

    // Codex signals
    {
        let s = st.clone();
        st.codex
            .mode_dd
            .connect_selected_notify(move |_| s.load_codex_view());
    }
    {
        let s = st.clone();
        st.codex
            .search_entry
            .connect_search_changed(move |_| s.load_codex_view());
    }
    {
        let s = st.clone();
        st.codex.listbox.connect_row_selected(move |_, row| {
            let Some(r) = row else { return };
            let idx = r.index();
            if idx < 0 {
                return;
            }
            let item = s.codex.rows.borrow().get(idx as usize).cloned();
            match item {
                None => {}
                Some(CodexRow::Thread(hit)) => {
                    s.codex.detail_title.set_text(&hit.title);
                    s.codex
                        .detail_path
                        .set_text(&format!("{} ({})", hit.id, hit.path));
                    s.codex.save_btn.set_visible(false);
                    s.codex.tv.set_editable(false);
                    s.codex.tv.set_cursor_visible(false);
                    if let Ok(Some(doc)) = s.store.get_doc(&hit.id) {
                        set_textview_text(&s.codex.tv, &doc.body);
                    }
                    *s.codex.selected.borrow_mut() = Some(CodexRow::Thread(hit));
                }
                Some(CodexRow::File(f)) => {
                    s.codex
                        .detail_title
                        .set_text(&format!("[{}] {}", f.root_label, f.title));
                    s.codex.detail_path.set_text(&f.path);
                    s.codex.save_btn.set_visible(true);
                    s.codex.tv.set_editable(true);
                    s.codex.tv.set_cursor_visible(true);
                    set_textview_text(&s.codex.tv, &f.raw_text);
                    *s.codex.selected.borrow_mut() = Some(CodexRow::File(f));
                }
            }
        });
    }
    {
        let s = st.clone();
        st.codex.save_btn.connect_clicked(move |_| {
            let sel = s.codex.selected.borrow().clone();
            if let Some(CodexRow::File(f)) = sel {
                let txt = get_textview_text(&s.codex.tv);
                match s.store.save_markdown_file(Path::new(&f.path), &txt) {
                    Ok(_) => {
                        s.toast(&format!("保存しました: {}", f.filename));
                        s.graph.dirty.set(true);
                        s.load_codex_view();
                    }
                    Err(e) => s.show_error("Codex 保存エラー", &e.to_string()),
                }
            }
        });
    }
    {
        let s = st.clone();
        st.codex.copy_btn.connect_clicked(move |_| {
            match s.codex.selected.borrow().clone() {
                Some(CodexRow::Thread(h)) => {
                    let body = get_textview_text(&s.codex.tv);
                    s.open_new_shared_note(&h.id, "/etc/nixos", "codex-thread-note", &h.title, &body);
                }
                Some(CodexRow::File(f)) => {
                    let stem = f.filename.strip_suffix(".md").unwrap_or(&f.filename);
                    s.open_new_shared_note(
                        "",
                        "/etc/nixos",
                        &format!("codex-{stem}"),
                        &format!("Codex {} からの抜粋", f.filename),
                        &get_textview_text(&s.codex.tv),
                    );
                }
                None => {}
            }
        });
    }
    {
        let s = st.clone();
        st.codex.new_btn.connect_clicked(move |_| {
            let dlg = adw::AlertDialog::new(Some("新規 Codex 指示メモを作成"), None);
            let bx = make_box(true, 8, "");
            let name_e = gtk::Entry::new();
            name_e.set_placeholder_text(Some("ノート識別名 (例: workflow-tips)"));
            let title_e = gtk::Entry::new();
            title_e.set_placeholder_text(Some("見出しタイトル"));
            bx.append(&name_e);
            bx.append(&title_e);
            dlg.set_extra_child(Some(&bx));
            dlg.add_response("cancel", "キャンセル");
            dlg.add_response("create", "作成");
            let s2 = s.clone();
            dlg.connect_response(None, move |_, resp| {
                if resp == "create" {
                    let nm = name_e.text().trim().to_string();
                    if nm.is_empty() {
                        return;
                    }
                    let tt = {
                        let t = title_e.text();
                        if t.trim().is_empty() {
                            nm.clone()
                        } else {
                            t.trim().to_string()
                        }
                    };
                    match s2
                        .store
                        .create_codex_note(&nm, &format!("# {tt}\n\n（ここに記述）\n"))
                    {
                        Ok(p) => {
                            let fnm = p.file_name().and_then(|x| x.to_str()).unwrap_or("");
                            s2.toast(&format!("Codex 指示メモを作成しました: {fnm}"));
                            s2.graph.dirty.set(true);
                            s2.load_codex_view();
                        }
                        Err(e) => s2.show_error("Codex メモ作成エラー", &e.to_string()),
                    }
                }
            });
            dlg.present(Some(&s.window));
        });
    }

    // OpenCode signals
    {
        let s = st.clone();
        st.opencode
            .search_entry
            .connect_search_changed(move |_| s.load_opencode_sessions());
    }
    {
        let s = st.clone();
        st.opencode
            .full_toggle
            .connect_toggled(move |_| s.refresh_opencode_detail());
    }
    {
        let s = st.clone();
        st.opencode.listbox.connect_row_selected(move |_, row| {
            let Some(r) = row else { return };
            let idx = r.index();
            if idx < 0 {
                return;
            }
            let hit = s.opencode.hits.borrow().get(idx as usize).cloned();
            if let Some(h) = hit {
                s.opencode.detail_title.set_text(if h.title.is_empty() {
                    &h.id
                } else {
                    &h.title
                });
                s.opencode.detail_meta.set_text(&format!(
                    "ID: {}  ·  更新: {}  ·  {}",
                    h.id,
                    format_timestamp(h.updated),
                    if h.project.is_empty() {
                        "—"
                    } else {
                        &h.project
                    }
                ));
                s.opencode.copy_btn.set_sensitive(true);
                *s.opencode.selected.borrow_mut() = Some(h);
                s.refresh_opencode_detail();
            }
        });
    }
    {
        let s = st.clone();
        st.opencode.copy_btn.connect_clicked(move |_| {
            let Some(h) = s.opencode.selected.borrow().clone() else {
                return;
            };
            let proj = if h.project.is_empty() {
                "/etc/nixos"
            } else {
                &h.project
            };
            let sid = h.id.strip_prefix("opencode:").unwrap_or(&h.id);
            let short_id: String = sid.chars().take(16).collect();
            let title = if h.title.is_empty() {
                "OpenCode 会話要点"
            } else {
                &h.title
            };
            let body = get_textview_text(&s.opencode.tv);
            s.open_new_shared_note(&h.id, proj, &format!("opencode-{short_id}"), title, &body);
        });
    }

    // Antigravity signals
    {
        let s = st.clone();
        st.agy
            .mode_dd
            .connect_selected_notify(move |_| s.load_antigravity_view());
    }
    {
        let s = st.clone();
        st.agy
            .search_entry
            .connect_search_changed(move |_| s.load_antigravity_view());
    }
    {
        let s = st.clone();
        st.agy
            .full_toggle
            .connect_toggled(move |_| s.refresh_agy_detail());
    }
    {
        let s = st.clone();
        st.agy.listbox.connect_row_selected(move |_, row| {
            let Some(r) = row else { return };
            let idx = r.index();
            if idx < 0 {
                return;
            }
            let item = s.agy.rows.borrow().get(idx as usize).cloned();
            match item {
                None => {}
                Some(AgyRow::Md(m)) => {
                    s.agy
                        .detail_title
                        .set_text(&format!("[{}] {}", m.root_label, m.title));
                    s.agy.detail_meta.set_text(&m.path);
                    s.agy.save_btn.set_visible(true);
                    s.agy.full_toggle.set_visible(false);
                    s.agy.tv.set_editable(true);
                    s.agy.tv.set_cursor_visible(true);
                    *s.agy.selected.borrow_mut() = Some(AgyRow::Md(m));
                    s.refresh_agy_detail();
                }
                Some(AgyRow::Session(h)) => {
                    s.agy.detail_title.set_text(if h.title.is_empty() {
                        &h.id
                    } else {
                        &h.title
                    });
                    s.agy
                        .detail_meta
                        .set_text(&format!("ID: {}  ·  更新: {}", h.id, format_timestamp(h.updated)));
                    s.agy.save_btn.set_visible(false);
                    s.agy.full_toggle.set_visible(true);
                    s.agy.tv.set_editable(false);
                    s.agy.tv.set_cursor_visible(false);
                    *s.agy.selected.borrow_mut() = Some(AgyRow::Session(h));
                    s.refresh_agy_detail();
                }
            }
        });
    }
    {
        let s = st.clone();
        st.agy.save_btn.connect_clicked(move |_| {
            if let Some(AgyRow::Md(m)) = s.agy.selected.borrow().clone() {
                let txt = get_textview_text(&s.agy.tv);
                match s.store.save_markdown_file(Path::new(&m.path), &txt) {
                    Ok(_) => {
                        s.toast(&format!("保存しました: {}", m.filename));
                        s.graph.dirty.set(true);
                        s.load_antigravity_view();
                    }
                    Err(e) => s.show_error("Antigravity 保存エラー", &e.to_string()),
                }
            }
        });
    }
    {
        let s = st.clone();
        st.agy.copy_btn.connect_clicked(move |_| {
            match s.agy.selected.borrow().clone() {
                Some(AgyRow::Session(h)) => {
                    let body = get_textview_text(&s.agy.tv);
                    let cid = h.id.strip_prefix("antigravity:").unwrap_or(&h.id);
                    let short_c: String = cid.chars().take(12).collect();
                    let proj = if h.project.is_empty() {
                        "/etc/nixos"
                    } else {
                        &h.project
                    };
                    s.open_new_shared_note(&h.id, proj, &format!("agy-{short_c}"), &h.title, &body);
                }
                Some(AgyRow::Md(m)) => {
                    let stem = m.filename.strip_suffix(".md").unwrap_or(&m.filename);
                    s.open_new_shared_note(
                        "",
                        "/etc/nixos",
                        &format!("agy-{stem}"),
                        &m.title,
                        &get_textview_text(&s.agy.tv),
                    );
                }
                None => {}
            }
        });
    }

    // Config & Backups signals
    {
        let s = st.clone();
        st.config.save_btn.connect_clicked(move |_| {
            let excl_src: Vec<String> = s
                .config
                .source_switches
                .iter()
                .filter(|(_, sw)| !sw.is_active())
                .map(|(src, _)| (*src).to_string())
                .collect();
            let excl_proj: Vec<String> = get_textview_text(&s.config.projects_tv)
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect();
            match s.store.save_config(&excl_src, &excl_proj) {
                Ok(_) => {
                    s.toast("除外設定を保存し、索引を更新しました");
                    s.graph.dirty.set(true);
                    s.load_config_and_backups();
                }
                Err(e) => s.show_error("除外設定エラー", &e.to_string()),
            }
        });
    }
    {
        let s = st.clone();
        st.config
            .reset_btn
            .connect_clicked(move |_| match s.store.reset_config() {
                Ok(_) => {
                    s.toast("config.json を削除し、すべて共有に戻しました");
                    s.graph.dirty.set(true);
                    s.load_config_and_backups();
                }
                Err(e) => s.show_error("エラー", &e.to_string()),
            });
    }
    // GitHub dedicated settings page signals
    {
        let s = st.clone();
        st.github.hero_sync_btn.connect_clicked(move |_| {
            s.run_github_sync_async(true);
        });
    }
    {
        let s = st.clone();
        st.github.hero_open_web_btn.connect_clicked(move |_| {
            s.open_current_github_web();
        });
    }
    {
        let s = st.clone();
        st.github.login_btn.connect_clicked(move |_| {
            s.open_github_login_dialog();
        });
    }
    {
        let s = st.clone();
        st.github.refresh_env_btn.connect_clicked(move |_| {
            s.run_github_env_refresh_async(true);
        });
    }
    {
        let s = st.clone();
        st.github.create_private_btn.connect_clicked(move |_| {
            s.open_create_private_repo_dialog();
        });
    }
    {
        let s = st.clone();
        st.github.pick_repo_btn.connect_clicked(move |_| {
            s.open_pick_existing_repo_dialog();
        });
    }
    {
        let s = st.clone();
        st.github.open_web_btn.connect_clicked(move |_| {
            s.open_current_github_web();
        });
    }
    {
        let s = st.clone();
        st.github.save_and_sync_btn.connect_clicked(move |_| {
            s.run_github_sync_async(true);
        });
    }
    {
        let s = st.clone();
        st.github.save_only_btn.connect_clicked(move |_| {
            s.save_github_settings_from_ui();
        });
    }
    {
        let s = st.clone();
        st.github.sync_now_btn.connect_clicked(move |_| {
            s.run_github_sync_async(true);
        });
    }
    {
        let s = st.clone();
        st.github.restore_btn.connect_clicked(move |_| {
            s.open_github_restore_dialog();
        });
    }
    {
        let s = st.clone();
        st.github.log_btn.connect_clicked(move |_| {
            s.open_github_log_dialog();
        });
    }
    {
        let s = st.clone();
        st.github.unlink_btn.connect_clicked(move |_| {
            s.open_github_unlink_dialog();
        });
    }
    {
        let s = st.clone();
        st.config.gh_open_page_btn.connect_clicked(move |_| {
            s.switch_to_page("github");
        });
    }
    {
        let s = st.clone();
        st.config.storage_open_page_btn.connect_clicked(move |_| {
            s.switch_to_page("storage");
        });
    }
    // Storage & Agent Import page signals
    {
        let s = st.clone();
        st.storage.change_dir_btn.connect_clicked(move |_| {
            s.open_change_data_dir_dialog();
        });
    }
    {
        let s = st.clone();
        st.storage.reset_dir_btn.connect_clicked(move |_| {
            s.open_reset_data_dir_dialog();
        });
    }
    {
        let s = st.clone();
        st.storage.open_dir_btn.connect_clicked(move |_| {
            let dir = s.store.paths().data;
            if let Err(e) = std::fs::create_dir_all(&dir) {
                s.show_error("フォルダ作成エラー", &e.to_string());
                return;
            }
            let uri = format!("file://{}", dir.display());
            if gtk::gio::AppInfo::launch_default_for_uri(&uri, gtk::gio::AppLaunchContext::NONE)
                .is_err()
                && std::process::Command::new("xdg-open").arg(&dir).spawn().is_err()
            {
                s.toast(&format!("保存先: {}", dir.display()));
            }
        });
    }
    {
        let s = st.clone();
        st.storage.import_local_btn.connect_clicked(move |_| {
            s.open_agent_import_dialog(None);
        });
    }
    {
        let s = st.clone();
        st.storage.import_dir_btn.connect_clicked(move |_| {
            let chooser = gtk::FileDialog::builder()
                .title("取り込み元のフォルダを選択")
                .build();
            let s2 = s.clone();
            chooser.select_folder(
                Some(&s.window),
                None::<&gtk::gio::Cancellable>,
                move |res| {
                    let Ok(file) = res else { return };
                    if let Some(dir) = file.path() {
                        s2.open_agent_import_dialog(Some(dir));
                    }
                },
            );
        });
    }
    {
        let s = st.clone();
        st.storage.add_source_btn.connect_clicked(move |_| {
            s.open_add_custom_source_dialog();
        });
    }
    {
        let s = st.clone();
        st.config.export_btn.connect_clicked(move |_| {
            s.open_export_dialog();
        });
    }
    {
        let s = st.clone();
        st.config.import_btn.connect_clicked(move |_| {
            s.open_import_dialog();
        });
    }
    {
        let s = st.clone();
        st.config
            .backup_diff_toggle
            .connect_toggled(move |_| s.refresh_backup_detail());
    }
    {
        let s = st.clone();
        st.config.backup_listbox.connect_row_selected(move |_, row| {
            let Some(r) = row else { return };
            let idx = r.index();
            if idx < 0 {
                return;
            }
            let bkp = s.config.backups.borrow().get(idx as usize).cloned();
            if let Some(it) = bkp {
                s.config
                    .backup_title
                    .set_text(&format!("[{}] {}", it.agent, it.original_name));
                s.config.backup_meta.set_text(&format!(
                    "バックアップ: {}  ·  元の場所: {}",
                    it.path,
                    if it.live_path.is_empty() {
                        "不明"
                    } else {
                        &it.live_path
                    }
                ));
                s.config
                    .backup_restore_btn
                    .set_sensitive(!it.live_path.is_empty());
                *s.config.selected_backup.borrow_mut() = Some(it);
                s.refresh_backup_detail();
            }
        });
    }
    {
        let s = st.clone();
        st.config.backup_restore_btn.connect_clicked(move |_| {
            let Some(it) = s.config.selected_backup.borrow().clone() else {
                return;
            };
            match s.store.restore_backup(Path::new(&it.path)) {
                Ok(dest) => {
                    s.toast(&format!("バックアップから復元しました: {}", dest.display()));
                    s.load_config_and_backups();
                }
                Err(e) => s.show_error("復元エラー", &e.to_string()),
            }
        });
    }

    // Index & Recall signals
    {
        let s = st.clone();
        st.index.btn_refresh.connect_clicked(move |_| {
            match s.store.refresh_index(false) {
                Ok((res, total)) => s.toast(&format!(
                    "差分更新完了: 変更 {}, 削除 {}, 合計 {total} 件",
                    res.changed, res.removed
                )),
                Err(e) => s.show_error("索引エラー", &e.to_string()),
            }
            s.graph.dirty.set(true);
            s.load_index_and_recall();
        });
    }
    {
        let s = st.clone();
        st.index.btn_force.connect_clicked(move |_| {
            match s.store.refresh_index(true) {
                Ok((_, total)) => s.toast(&format!("全件再構築が完了しました（合計 {total} 件）")),
                Err(e) => s.show_error("索引エラー", &e.to_string()),
            }
            s.graph.dirty.set(true);
            s.load_index_and_recall();
        });
    }
    {
        let s = st.clone();
        st.index.btn_recreate.connect_clicked(move |_| {
            match s.store.rebuild_index_from_scratch() {
                Ok((_, total)) => s.toast(&format!("index.sqlite を再生成しました（合計 {total} 件）")),
                Err(e) => s.show_error("再生成エラー", &e.to_string()),
            }
            s.graph.dirty.set(true);
            s.load_index_and_recall();
        });
    }
    {
        let s = st.clone();
        st.index.hooks_btn.connect_clicked(move |_| {
            let (logs, errs) = s.store.run_install(Some(true));
            s.toast(&crate::install::format_install_logs_summary(&logs, &errs));
            s.load_index_and_recall();
        });
    }
    {
        let s = st.clone();
        st.index.nohooks_btn.connect_clicked(move |_| {
            let (logs, errs) = s.store.run_install(Some(false));
            s.toast(&crate::install::format_install_logs_summary(&logs, &errs));
            s.load_index_and_recall();
        });
    }
    {
        let s = st.clone();
        st.index.clear_rec_btn.connect_clicked(move |_| {
            s.store.clear_recall_log();
            s.toast("recall.log をクリアしました");
            s.load_index_and_recall();
        });
    }
    {
        let s = st.clone();
        st.index
            .recall_only_injected
            .connect_toggled(move |_| s.load_index_and_recall());
    }
}

impl Clone for CodexRow {
    fn clone(&self) -> Self {
        match self {
            Self::Thread(h) => Self::Thread(h.clone()),
            Self::File(f) => Self::File(f.clone()),
        }
    }
}

impl Clone for AgyRow {
    fn clone(&self) -> Self {
        match self {
            Self::Session(h) => Self::Session(h.clone()),
            Self::Md(m) => Self::Md(m.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn sections_and_page_meta_cover_all_pages() {
        let mut seen = HashSet::new();
        for &(_sec_title, items) in SECTIONS {
            for &(pid, icon, label) in items {
                assert!(seen.insert(pid), "duplicate page id: {pid}");
                assert!(!icon.is_empty(), "empty icon for {pid}");
                assert!(!label.is_empty(), "empty label for {pid}");
                let (title, subtitle) = page_meta(pid);
                assert!(!title.is_empty(), "empty title for {pid}");
                assert!(!subtitle.is_empty(), "empty subtitle for {pid}");
                assert_ne!(title, "AI 共有記憶", "missing page_meta entry for {pid}");
            }
        }
        assert_eq!(seen.len(), 13);
    }

    #[test]
    fn style_css_has_light_and_dark_themes() {
        assert!(STYLE_CSS.contains("--mm-canvas"));
        assert!(STYLE_CSS.contains("@media (prefers-color-scheme: dark)"));
        assert!(STYLE_CSS.contains("--accent-bg-color"));
        assert!(STYLE_CSS.contains("--macos-selection-bg-color"));
        assert!(!STYLE_CSS.contains("#2563eb"));
        assert!(!STYLE_CSS.contains("#161b26"));
        assert!(!STYLE_CSS.contains("windowcontrols"));
    }

    #[test]
    fn glass_sidebar_css_matches_spec() {
        let css = glass::css(
            GLASS_SIDEBAR_SELECTORS,
            GLASS_SIDEBAR_LIGHT_RGB,
            GLASS_SIDEBAR_DARK_RGB,
            0.6,
        );
        assert!(css.contains(GLASS_SIDEBAR_SELECTORS[0]));
        assert!(css.contains("rgba(242, 242, 246, 0.830)"));
        assert!(css.contains("@media (prefers-color-scheme: dark)"));
        assert!(css.contains("rgba(41, 43, 50, 0.882)"));
    }
}
