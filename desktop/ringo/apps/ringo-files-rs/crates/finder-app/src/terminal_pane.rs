//! Embedded pure-Rust terminal drawer for Files(RS).
//!
//! Embeds `ringo_term_widget::TerminalSession` directly (zero libvte / external process)
//! alongside an interactive structured Activity Log console, a draggable horizontal
//! `gtk::Paned` split mode, bidirectional CWD sync, live ANSI echo of GUI file operations,
//! CLI command capture, and a draggable vertical height-resize grip.

use std::cell::{Cell, RefCell};
use std::ffi::CStr;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use chrono::Local;
use finder_model::{tr, user_dirs};
use finder_ops::OpProgress;
use gtk::prelude::*;
use ringo_pty::foreground_cwd;
use ringo_term_config::config::{default_config_home, default_state_home};
use ringo_term_config::{
    load_active_accent_bundle, resolve_theme, Action, Config, TerminalPalette,
};
use ringo_term_widget::{TerminalSession, TerminalSessionOptions};
use ringo_vt::PromptMarkKind;

use crate::artwork::VectorIcon;
use crate::glass;

pub const MIN_TERMINAL_HEIGHT: i32 = 110;
pub const MIN_FILES_HEIGHT: i32 = 120;
pub const MIN_SPLIT_PANE_WIDTH: i32 = 180;
pub const DEFAULT_SPLIT_PERCENT: i32 = 56;
const MAX_LOG_ENTRIES: usize = 300;
const INLINE_THROTTLE: Duration = Duration::from_millis(80);
const CLI_CMD_TITLE_PREFIX: &str = "__ringo_cmd:";

const EMBEDDED_FISH_INIT: &str = r#"
function __ringo_osc7 --on-variable PWD
    printf '\033]7;file://%s%s\007' (hostname) (string escape --style=url -- "$PWD")
end
function __ringo_prompt_start --on-event fish_prompt
    set -l last_status $status
    printf '\033]133;D;%d\007\033]133;A\007' $last_status
end
function __ringo_preexec --on-event fish_preexec
    printf '\033]2;__ringo_cmd:%s\007\033]133;C\007' "$argv[1]"
end
function __ringo_repaint --on-signal USR1
    commandline -f repaint
end
__ringo_osc7
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalPaneMode {
    Shell,
    Log,
    Split,
}

impl TerminalPaneMode {
    pub fn from_pref(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "log" => Self::Log,
            "split" => Self::Split,
            _ => Self::Shell,
        }
    }

    pub fn as_pref(self) -> &'static str {
        match self {
            Self::Shell => "shell",
            Self::Log => "log",
            Self::Split => "split",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogCategory {
    FileOp,
    Nav,
    Terminal,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogFilter {
    All,
    FileOp,
    Nav,
    Error,
}

impl LogFilter {
    pub fn matches(self, entry: &OpLogEntry) -> bool {
        match self {
            Self::All => true,
            Self::FileOp => entry.category == LogCategory::FileOp,
            Self::Nav => entry.category == LogCategory::Nav,
            Self::Error => {
                entry.category == LogCategory::Error || matches!(entry.status, LogStatus::Err(_))
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogSource {
    Gui,
    Cli,
    Fs,
}

impl LogSource {
    fn badge_text(self) -> &'static str {
        match self {
            Self::Gui => "GUI",
            Self::Cli => "CLI",
            Self::Fs => "FS",
        }
    }

    fn css_class(self) -> &'static str {
        match self {
            Self::Gui => "finder-log-badge-gui",
            Self::Cli => "finder-log-badge-cli",
            Self::Fs => "finder-log-badge-fs",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogStatus {
    Running(String),
    Ok(String),
    Cancelled,
    Err(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpLogEntry {
    pub id: u64,
    pub timestamp: String,
    pub category: LogCategory,
    pub source: LogSource,
    pub cmd: String,
    pub args: Vec<String>,
    pub target_path: Option<PathBuf>,
    pub status: LogStatus,
}

#[derive(Clone)]
pub struct TerminalPaneCallbacks {
    pub on_cwd_changed: Rc<dyn Fn(PathBuf)>,
    pub on_command_finished: Rc<dyn Fn()>,
    pub on_close_requested: Rc<dyn Fn()>,
    pub on_open_external: Rc<dyn Fn()>,
    pub on_request_selected_paths: Rc<dyn Fn() -> Vec<PathBuf>>,
    pub on_sync_cwd_toggled: Rc<dyn Fn(bool)>,
    pub on_drag_resize_delta: Rc<dyn Fn(f64)>,
    pub on_reveal_path: Rc<dyn Fn(PathBuf)>,
    pub on_mode_changed: Rc<dyn Fn(TerminalPaneMode)>,
    pub on_split_percent_changed: Rc<dyn Fn(i32)>,
}

struct StreamingOpState {
    op_id: u64,
    entry_id: u64,
    cmd: String,
    args_display: String,
    inline_active: bool,
    last_inline_update: Instant,
    status_label: Option<gtk::Label>,
}

pub struct EmbeddedTerminalPane {
    root: gtk::Box,
    inner: Rc<PaneInner>,
}

struct PaneInner {
    callbacks: TerminalPaneCallbacks,
    mode: Cell<TerminalPaneMode>,
    mode_sync_guard: Cell<bool>,
    split_percent: Cell<i32>,
    split_pos_guard: Cell<bool>,
    sync_cwd_enabled: Cell<bool>,
    sync_btn_guard: Cell<bool>,
    is_fish: Cell<bool>,
    session: RefCell<Option<Rc<TerminalSession>>>,
    last_shell_cwd: RefCell<Option<PathBuf>>,
    last_finder_synced_cwd: RefCell<Option<PathBuf>>,
    last_nav_logged_cwd: RefCell<Option<PathBuf>>,
    pending_cli_cmd: RefCell<Option<String>>,
    cwd_poll_running: Cell<bool>,
    entries: RefCell<Vec<OpLogEntry>>,
    next_entry_id: Cell<u64>,
    log_filter: Cell<LogFilter>,
    filter_sync_guard: Cell<bool>,
    active_streaming: RefCell<Option<StreamingOpState>>,
    header: gtk::Box,
    split_paned: gtk::Paned,
    grip_icon_box: gtk::Box,
    cwd_label: gtk::Label,
    op_badge: gtk::Label,
    sync_cwd_btn: gtk::ToggleButton,
    popout_btn: gtk::Button,
    close_btn: gtk::Button,
    shell_container: gtk::Box,
    exited_bar: gtk::Box,
    log_container: gtk::Box,
    log_count_label: gtk::Label,
    log_stack: gtk::Stack,
    log_scroll: gtk::ScrolledWindow,
    log_list: gtk::ListBox,
    log_empty_title: gtk::Label,
    filter_all_btn: gtk::ToggleButton,
    filter_ops_btn: gtk::ToggleButton,
    filter_nav_btn: gtk::ToggleButton,
    filter_err_btn: gtk::ToggleButton,
    mode_shell_btn: gtk::ToggleButton,
    mode_log_btn: gtk::ToggleButton,
    mode_split_btn: gtk::ToggleButton,
    last_start_dir: RefCell<PathBuf>,
    _theme_handles: RefCell<Vec<gio::Settings>>,
    _glass_tint_guard: RefCell<Option<glass::GlassTintGuard>>,
}

pub fn clamp_terminal_height(requested: i32, total_h: i32) -> i32 {
    if total_h <= MIN_TERMINAL_HEIGHT + MIN_FILES_HEIGHT {
        return MIN_TERMINAL_HEIGHT;
    }
    requested.clamp(MIN_TERMINAL_HEIGHT, total_h - MIN_FILES_HEIGHT)
}

pub fn clamp_split_percent(pct: i32) -> i32 {
    pct.clamp(25, 75)
}

pub fn shell_escape_path(s: &str) -> String {
    if s.is_empty() {
        return "''".to_string();
    }
    let needs_quote = s.chars().any(|c| {
        c.is_whitespace()
            || matches!(
                c,
                '\'' | '"'
                    | '\\'
                    | '$'
                    | '`'
                    | '&'
                    | '|'
                    | ';'
                    | '<'
                    | '>'
                    | '('
                    | ')'
                    | '['
                    | ']'
                    | '{'
                    | '}'
                    | '*'
                    | '?'
                    | '#'
                    | '~'
                    | '!'
            )
    });
    if needs_quote {
        format!("'{}'", s.replace('\'', "'\\''"))
    } else {
        s.to_string()
    }
}

pub fn format_op_command(cmd: &str, args: &[String]) -> String {
    if args.is_empty() {
        return cmd.to_string();
    }
    let escaped: Vec<String> = args.iter().map(|a| shell_escape_path(a)).collect();
    format!("{cmd} {}", escaped.join(" "))
}

pub fn format_progress_bar(frac: f64, width: usize) -> String {
    let f = if frac.is_finite() {
        frac.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let filled = (f * width as f64).round() as usize;
    let empty = width.saturating_sub(filled);
    let mut bar = String::with_capacity(width * 3 + 2);
    bar.push('[');
    for _ in 0..filled {
        bar.push('█');
    }
    for _ in 0..empty {
        bar.push('░');
    }
    bar.push(']');
    bar
}

pub fn format_entry_plain_line(entry: &OpLogEntry) -> String {
    let cmd_line = format_op_command(&entry.cmd, &entry.args);
    let status = match &entry.status {
        LogStatus::Running(s) => format!("… {s}"),
        LogStatus::Ok(s) if s.is_empty() => "✓".to_string(),
        LogStatus::Ok(s) => format!("✓ {s}"),
        LogStatus::Cancelled => "• Cancelled".to_string(),
        LogStatus::Err(s) if s.is_empty() => "✗ Error".to_string(),
        LogStatus::Err(s) => format!("✗ {s}"),
    };
    format!(
        "[{}] [{}] $ {}  {}",
        entry.timestamp,
        entry.source.badge_text(),
        cmd_line,
        status
    )
}

fn status_label_and_class(status: &LogStatus) -> (String, &'static str) {
    match status {
        LogStatus::Running(s) => (s.clone(), "finder-log-status-run"),
        LogStatus::Ok(s) => {
            let txt = if s.is_empty() {
                format!("✓ {}", tr("Done"))
            } else {
                format!("✓ {s}")
            };
            (txt, "finder-log-status-ok")
        }
        LogStatus::Cancelled => (format!("• {}", tr("Cancelled")), "finder-log-status-run"),
        LogStatus::Err(s) => {
            let txt = if s.is_empty() {
                format!("✗ {}", tr("Error"))
            } else {
                format!("✗ {s}")
            };
            (txt, "finder-log-status-err")
        }
    }
}

fn format_display_cwd(path: &Path) -> String {
    let home = user_dirs().home;
    if !home.as_os_str().is_empty() {
        if path == home {
            return "~".to_string();
        }
        if let Ok(rel) = path.strip_prefix(&home) {
            return format!("~/{}", rel.display());
        }
    }
    path.display().to_string()
}

fn paths_equal(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    if let (Ok(ca), Ok(cb)) = (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        return ca == cb;
    }
    false
}

fn detect_default_shell() -> String {
    if let Ok(sh) = std::env::var("SHELL") {
        if !sh.trim().is_empty() && Path::new(&sh).exists() {
            return sh;
        }
    }
    unsafe {
        let uid = libc::getuid();
        let pw = libc::getpwuid(uid);
        if !pw.is_null() && !(*pw).pw_shell.is_null() {
            let s = CStr::from_ptr((*pw).pw_shell).to_string_lossy().into_owned();
            if !s.is_empty() && Path::new(&s).exists() {
                return s;
            }
        }
    }
    "/bin/sh".to_string()
}

pub(crate) fn embedded_terminal_overlay_alpha(glass_tint: f64) -> f64 {
    let t = if glass_tint.is_finite() {
        glass_tint.clamp(0.0, 1.0)
    } else {
        0.5
    };
    ((0.24 + 0.24 * t) * 1000.0).round() / 1000.0
}

pub(crate) fn apply_embedded_glass_opacity(cfg: &mut Config, glass_tint: f64) {
    if cfg.ringo_glass_tint_sync && cfg.background_opacity < 0.999 {
        cfg.background_opacity = embedded_terminal_overlay_alpha(glass_tint);
        cfg.ringo_glass_tint_sync = false;
    }
}

fn compute_embedded_config(glass_tint: f64) -> Config {
    let mut cfg = Config::load_default(&[]);
    cfg.window_padding_x = 8;
    cfg.window_padding_y = 6;
    apply_embedded_glass_opacity(&mut cfg, glass_tint);
    cfg
}

fn compute_embedded_palette(config: &Config, dark: bool) -> TerminalPalette {
    let bundle = load_active_accent_bundle(&default_state_home(), None);
    let mut p = bundle.for_mode(dark).clone();

    if !config.ringo_accent_sync {
        if let Some(ref theme_spec) = config.theme {
            if let Some(t) = resolve_theme(theme_spec, dark, &default_config_home()) {
                p.background = t.background;
                p.foreground = t.foreground;
                p.cursor_color = t.cursor_color;
                p.cursor_text = t.cursor_text;
                p.selection_background = t.selection_background;
                p.selection_foreground = t.selection_foreground;
                p.palette = t.palette;
            }
        }
    }

    if let Some(c) = config.background {
        p.background = c;
    }
    if let Some(c) = config.foreground {
        p.foreground = c;
    }
    if let Some(c) = config.cursor_color {
        p.cursor_color = c;
    }
    if let Some(c) = config.cursor_text {
        p.cursor_text = c;
    }
    if let Some(c) = config.selection_background {
        p.selection_background = c;
    }
    if let Some(c) = config.selection_foreground {
        p.selection_foreground = c;
    }
    for (i, ov) in config.palette.iter().enumerate() {
        if let Some(c) = ov {
            p.palette[i] = *c;
        }
    }
    p
}

fn now_hms() -> String {
    Local::now().format("%H:%M:%S").to_string()
}

fn shorten_inline(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn progress_summary_text(p: &OpProgress) -> (f64, String) {
    let frac = if p.total_bytes > 0 {
        (p.completed_bytes as f64 / p.total_bytes as f64).clamp(0.0, 1.0)
    } else if p.total_files > 0 {
        (p.completed_files as f64 / p.total_files as f64).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let pct = (frac * 100.0).round() as i32;
    let detail = if p.total_files > 0 {
        format!(
            "{pct}% ({}/{}) {}",
            p.completed_files.min(p.total_files),
            p.total_files,
            shorten_inline(&p.current_item, 36)
        )
    } else if p.total_bytes > 0 {
        format!("{pct}% {}", shorten_inline(&p.current_item, 40))
    } else {
        shorten_inline(&p.current_item, 44)
    };
    (frac, detail)
}

fn attach_grip_drag(widget: &impl IsA<gtk::Widget>, on_delta: Rc<dyn Fn(f64)>) {
    widget.set_cursor_from_name(Some("ns-resize"));
    let drag = gtk::GestureDrag::new();
    drag.set_button(1);
    drag.connect_drag_update(move |_, _, off_y| {
        if off_y.abs() >= 1.0 {
            on_delta(off_y);
        }
    });
    widget.add_controller(drag);
}

impl EmbeddedTerminalPane {
    pub fn new(
        initial_sync_cwd: bool,
        initial_mode: TerminalPaneMode,
        initial_split_percent: i32,
        callbacks: TerminalPaneCallbacks,
    ) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.add_css_class("finder-terminal-pane");
        root.set_hexpand(true);
        root.set_vexpand(false);
        root.set_size_request(-1, MIN_TERMINAL_HEIGHT);

        // Header bar with drag grip, mode segmented toggle, CWD pill, badge, and actions
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        header.add_css_class("finder-terminal-header");
        header.set_vexpand(false);

        let grip_box = gtk::Box::new(gtk::Orientation::Horizontal, 5);
        grip_box.add_css_class("finder-terminal-grip");
        grip_box.set_valign(gtk::Align::Center);
        grip_box.set_tooltip_text(Some(&tr("Drag to resize terminal")));
        let grip_icon_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        grip_icon_box.set_valign(gtk::Align::Center);
        let grip_title = gtk::Label::new(Some(&tr("Terminal")));
        grip_title.add_css_class("finder-terminal-title");
        grip_box.append(&grip_icon_box);
        grip_box.append(&grip_title);
        attach_grip_drag(&grip_box, Rc::clone(&callbacks.on_drag_resize_delta));

        // Mode switcher: Terminal | Activity Log | Split
        let mode_seg = gtk::Box::new(gtk::Orientation::Horizontal, 1);
        mode_seg.add_css_class("finder-terminal-mode-seg");
        mode_seg.set_valign(gtk::Align::Center);

        let mode_shell_btn = gtk::ToggleButton::with_label(&tr("Terminal"));
        mode_shell_btn.add_css_class("finder-terminal-mode-btn");
        mode_shell_btn.set_active(initial_mode == TerminalPaneMode::Shell);

        let mode_log_btn = gtk::ToggleButton::with_label(&tr("Activity Log"));
        mode_log_btn.add_css_class("finder-terminal-mode-btn");
        mode_log_btn.set_group(Some(&mode_shell_btn));
        mode_log_btn.set_active(initial_mode == TerminalPaneMode::Log);

        let mode_split_btn = gtk::ToggleButton::with_label(&tr("Split"));
        mode_split_btn.add_css_class("finder-terminal-mode-btn");
        mode_split_btn.set_group(Some(&mode_shell_btn));
        mode_split_btn.set_active(initial_mode == TerminalPaneMode::Split);

        mode_seg.append(&mode_shell_btn);
        mode_seg.append(&mode_log_btn);
        mode_seg.append(&mode_split_btn);

        let cwd_label = gtk::Label::new(Some("~"));
        cwd_label.add_css_class("finder-terminal-cwd");
        cwd_label.set_ellipsize(pango::EllipsizeMode::Middle);
        cwd_label.set_max_width_chars(34);
        cwd_label.set_valign(gtk::Align::Center);

        let op_badge = gtk::Label::new(None);
        op_badge.add_css_class("finder-terminal-op-badge");
        op_badge.set_ellipsize(pango::EllipsizeMode::End);
        op_badge.set_max_width_chars(28);
        op_badge.set_valign(gtk::Align::Center);
        op_badge.set_visible(false);

        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        spacer.set_vexpand(false);
        spacer.set_valign(gtk::Align::Fill);
        spacer.set_tooltip_text(Some(&tr("Drag to resize terminal")));
        attach_grip_drag(&spacer, Rc::clone(&callbacks.on_drag_resize_delta));

        let sync_cwd_btn = gtk::ToggleButton::with_label(&tr("Sync folder"));
        sync_cwd_btn.add_css_class("finder-terminal-header-btn");
        sync_cwd_btn.set_valign(gtk::Align::Center);
        sync_cwd_btn.set_active(initial_sync_cwd);
        sync_cwd_btn.set_tooltip_text(Some(&tr("Automatically sync folder with terminal")));

        let insert_sel_btn = gtk::Button::with_label(&tr("Insert path"));
        insert_sel_btn.add_css_class("finder-terminal-header-btn");
        insert_sel_btn.set_valign(gtk::Align::Center);
        insert_sel_btn.set_tooltip_text(Some(&tr("Insert selected paths into terminal")));

        let clear_btn = gtk::Button::from_icon_name("edit-clear-symbolic");
        clear_btn.add_css_class("flat");
        clear_btn.add_css_class("finder-terminal-icon-btn");
        clear_btn.set_valign(gtk::Align::Center);
        clear_btn.set_tooltip_text(Some(&tr("Clear")));

        let popout_btn = gtk::Button::new();
        popout_btn.add_css_class("flat");
        popout_btn.add_css_class("finder-terminal-icon-btn");
        popout_btn.set_valign(gtk::Align::Center);
        popout_btn.set_tooltip_text(Some(&tr("Open in External Terminal")));

        let close_btn = gtk::Button::new();
        close_btn.add_css_class("flat");
        close_btn.add_css_class("finder-terminal-icon-btn");
        close_btn.set_valign(gtk::Align::Center);
        close_btn.set_tooltip_text(Some(&tr("Close Terminal")));

        header.append(&grip_box);
        header.append(&mode_seg);
        header.append(&cwd_label);
        header.append(&op_badge);
        header.append(&spacer);
        header.append(&sync_cwd_btn);
        header.append(&insert_sel_btn);
        header.append(&clear_btn);
        header.append(&popout_btn);
        header.append(&close_btn);

        // Draggable horizontal split pane: interactive shell (left) | Activity Log console (right)
        let split_paned = gtk::Paned::new(gtk::Orientation::Horizontal);
        split_paned.add_css_class("finder-terminal-split-paned");
        split_paned.set_hexpand(true);
        split_paned.set_vexpand(true);
        split_paned.set_wide_handle(true);
        split_paned.set_tooltip_text(None);

        let shell_container = gtk::Box::new(gtk::Orientation::Vertical, 0);
        shell_container.set_hexpand(true);
        shell_container.set_vexpand(true);

        let exited_bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        exited_bar.add_css_class("finder-terminal-exited-bar");
        exited_bar.set_halign(gtk::Align::Center);
        exited_bar.set_valign(gtk::Align::Center);
        exited_bar.set_vexpand(true);
        exited_bar.set_visible(false);
        let exited_lbl = gtk::Label::new(Some(&tr("Shell exited")));
        exited_lbl.add_css_class("finder-muted");
        let restart_btn = gtk::Button::with_label(&tr("Restart"));
        restart_btn.add_css_class("finder-capsule-btn");
        exited_bar.append(&exited_lbl);
        exited_bar.append(&restart_btn);
        shell_container.append(&exited_bar);

        // Interactive structured Activity Log console
        let log_container = gtk::Box::new(gtk::Orientation::Vertical, 0);
        log_container.add_css_class("finder-terminal-log-pane");
        log_container.set_hexpand(true);
        log_container.set_vexpand(true);

        let log_subbar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        log_subbar.add_css_class("finder-log-subbar");
        log_subbar.set_vexpand(false);
        log_subbar.set_overflow(gtk::Overflow::Hidden);

        let log_title = gtk::Label::new(Some(&tr("Activity Log")));
        log_title.add_css_class("finder-log-title");
        log_title.set_valign(gtk::Align::Center);

        let log_count_label = gtk::Label::new(Some("0"));
        log_count_label.add_css_class("finder-log-count");
        log_count_label.set_valign(gtk::Align::Center);

        let filter_scroll = gtk::ScrolledWindow::new();
        filter_scroll.set_hexpand(true);
        filter_scroll.set_vexpand(false);
        filter_scroll.set_policy(gtk::PolicyType::External, gtk::PolicyType::Never);
        filter_scroll.set_propagate_natural_width(false);
        filter_scroll.set_min_content_width(0);
        filter_scroll.set_valign(gtk::Align::Center);

        let filter_box = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        filter_box.set_valign(gtk::Align::Center);

        let filter_all_btn = gtk::ToggleButton::with_label(&tr("All"));
        filter_all_btn.add_css_class("finder-log-filter-btn");
        filter_all_btn.set_active(true);

        let filter_ops_btn = gtk::ToggleButton::with_label(&tr("File Ops"));
        filter_ops_btn.add_css_class("finder-log-filter-btn");
        filter_ops_btn.set_group(Some(&filter_all_btn));

        let filter_nav_btn = gtk::ToggleButton::with_label(&tr("Navigation"));
        filter_nav_btn.add_css_class("finder-log-filter-btn");
        filter_nav_btn.set_group(Some(&filter_all_btn));

        let filter_err_btn = gtk::ToggleButton::with_label(&tr("Errors"));
        filter_err_btn.add_css_class("finder-log-filter-btn");
        filter_err_btn.set_group(Some(&filter_all_btn));

        filter_box.append(&filter_all_btn);
        filter_box.append(&filter_ops_btn);
        filter_box.append(&filter_nav_btn);
        filter_box.append(&filter_err_btn);
        filter_scroll.set_child(Some(&filter_box));

        let copy_log_btn = gtk::Button::from_icon_name("edit-copy-symbolic");
        copy_log_btn.add_css_class("flat");
        copy_log_btn.add_css_class("finder-terminal-icon-btn");
        copy_log_btn.set_valign(gtk::Align::Center);
        copy_log_btn.set_tooltip_text(Some(&tr("Copy Log")));

        let clear_log_btn = gtk::Button::from_icon_name("edit-clear-symbolic");
        clear_log_btn.add_css_class("flat");
        clear_log_btn.add_css_class("finder-terminal-icon-btn");
        clear_log_btn.set_valign(gtk::Align::Center);
        clear_log_btn.set_tooltip_text(Some(&tr("Clear")));

        log_subbar.append(&log_title);
        log_subbar.append(&log_count_label);
        log_subbar.append(&filter_scroll);
        log_subbar.append(&copy_log_btn);
        log_subbar.append(&clear_log_btn);

        let log_stack = gtk::Stack::new();
        log_stack.set_hexpand(true);
        log_stack.set_vexpand(true);

        let log_empty_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
        log_empty_box.add_css_class("finder-log-empty-box");
        log_empty_box.set_halign(gtk::Align::Center);
        log_empty_box.set_valign(gtk::Align::Center);
        log_empty_box.set_vexpand(true);
        let empty_icon = gtk::Image::from_icon_name("utilities-terminal-symbolic");
        empty_icon.set_pixel_size(24);
        empty_icon.set_opacity(0.45);
        let log_empty_title = gtk::Label::new(Some(&tr("No activity logged yet")));
        log_empty_title.add_css_class("finder-log-empty-title");
        log_empty_title.set_wrap(true);
        log_empty_title.set_max_width_chars(24);
        let log_empty_sub = gtk::Label::new(Some(&tr(
            "File operations, folder navigation, and terminal commands appear here in real time.",
        )));
        log_empty_sub.add_css_class("finder-log-empty-sub");
        log_empty_sub.set_wrap(true);
        log_empty_sub.set_max_width_chars(30);
        log_empty_sub.set_justify(gtk::Justification::Center);
        log_empty_box.append(&empty_icon);
        log_empty_box.append(&log_empty_title);
        log_empty_box.append(&log_empty_sub);

        let log_scroll = gtk::ScrolledWindow::new();
        log_scroll.set_hexpand(true);
        log_scroll.set_vexpand(true);
        log_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        log_scroll.set_propagate_natural_width(false);
        log_scroll.set_min_content_width(0);

        let log_list = gtk::ListBox::new();
        log_list.add_css_class("finder-log-list");
        log_list.set_selection_mode(gtk::SelectionMode::None);
        log_list.set_hexpand(true);
        log_list.set_vexpand(true);
        log_scroll.set_child(Some(&log_list));

        log_stack.add_named(&log_empty_box, Some("empty"));
        log_stack.add_named(&log_scroll, Some("list"));
        log_stack.set_visible_child_name("empty");

        log_container.append(&log_subbar);
        log_container.append(&log_stack);

        split_paned.set_start_child(Some(&shell_container));
        split_paned.set_end_child(Some(&log_container));
        split_paned.set_resize_start_child(true);
        split_paned.set_shrink_start_child(false);
        split_paned.set_resize_end_child(true);
        split_paned.set_shrink_end_child(false);

        root.append(&header);
        root.append(&split_paned);

        let inner = Rc::new(PaneInner {
            callbacks,
            mode: Cell::new(initial_mode),
            mode_sync_guard: Cell::new(false),
            split_percent: Cell::new(clamp_split_percent(initial_split_percent)),
            split_pos_guard: Cell::new(false),
            sync_cwd_enabled: Cell::new(initial_sync_cwd),
            sync_btn_guard: Cell::new(false),
            is_fish: Cell::new(false),
            session: RefCell::new(None),
            last_shell_cwd: RefCell::new(None),
            last_finder_synced_cwd: RefCell::new(None),
            last_nav_logged_cwd: RefCell::new(None),
            pending_cli_cmd: RefCell::new(None),
            cwd_poll_running: Cell::new(false),
            entries: RefCell::new(Vec::new()),
            next_entry_id: Cell::new(1),
            log_filter: Cell::new(LogFilter::All),
            filter_sync_guard: Cell::new(false),
            active_streaming: RefCell::new(None),
            header,
            split_paned: split_paned.clone(),
            grip_icon_box,
            cwd_label,
            op_badge,
            sync_cwd_btn: sync_cwd_btn.clone(),
            popout_btn: popout_btn.clone(),
            close_btn: close_btn.clone(),
            shell_container,
            exited_bar,
            log_container,
            log_count_label,
            log_stack,
            log_scroll,
            log_list,
            log_empty_title,
            filter_all_btn: filter_all_btn.clone(),
            filter_ops_btn: filter_ops_btn.clone(),
            filter_nav_btn: filter_nav_btn.clone(),
            filter_err_btn: filter_err_btn.clone(),
            mode_shell_btn: mode_shell_btn.clone(),
            mode_log_btn: mode_log_btn.clone(),
            mode_split_btn: mode_split_btn.clone(),
            last_start_dir: RefCell::new(user_dirs().home),
            _theme_handles: RefCell::new(Vec::new()),
            _glass_tint_guard: RefCell::new(None),
        });

        inner.apply_mode_layout(initial_mode);
        inner.refresh_theme();

        // Track user drags on the horizontal split divider
        {
            let iw = Rc::downgrade(&inner);
            split_paned.connect_position_notify(move |p| {
                let Some(i) = iw.upgrade() else {
                    return;
                };
                if i.mode.get() != TerminalPaneMode::Split || i.split_pos_guard.get() {
                    return;
                }
                let total_w = p.width();
                if total_w >= MIN_SPLIT_PANE_WIDTH * 2 {
                    let raw_pct = ((p.position() as f64 / total_w as f64) * 100.0).round() as i32;
                    let pct = clamp_split_percent(raw_pct);
                    if pct != i.split_percent.get() {
                        i.split_percent.set(pct);
                        (i.callbacks.on_split_percent_changed)(pct);
                    }
                }
            });
        }

        // Live theme / accent sync
        {
            let iw = Rc::downgrade(&inner);
            let handles = glass::connect_theme_changed(move || {
                if let Some(i) = iw.upgrade() {
                    i.refresh_theme();
                }
            });
            *inner._theme_handles.borrow_mut() = handles;
        }
        {
            let iw = Rc::downgrade(&inner);
            let guard = glass::connect_glass_tint_changed(move |tint| {
                if let Some(i) = iw.upgrade() {
                    i.refresh_glass_tint(tint);
                }
            });
            *inner._glass_tint_guard.borrow_mut() = Some(guard);
        }
        {
            let iw = Rc::downgrade(&inner);
            root.connect_scale_factor_notify(move |_| {
                if let Some(i) = iw.upgrade() {
                    i.refresh_icons();
                }
            });
        }

        // Mode switcher buttons
        for (btn, mode) in [
            (&mode_shell_btn, TerminalPaneMode::Shell),
            (&mode_log_btn, TerminalPaneMode::Log),
            (&mode_split_btn, TerminalPaneMode::Split),
        ] {
            let iw = Rc::downgrade(&inner);
            btn.connect_toggled(move |b| {
                if !b.is_active() {
                    return;
                }
                if let Some(i) = iw.upgrade() {
                    if !i.mode_sync_guard.get() {
                        i.set_mode(mode, true);
                    }
                }
            });
        }

        // Log filter buttons
        for (btn, filter) in [
            (&filter_all_btn, LogFilter::All),
            (&filter_ops_btn, LogFilter::FileOp),
            (&filter_nav_btn, LogFilter::Nav),
            (&filter_err_btn, LogFilter::Error),
        ] {
            let iw = Rc::downgrade(&inner);
            btn.connect_toggled(move |b| {
                if !b.is_active() {
                    return;
                }
                if let Some(i) = iw.upgrade() {
                    if !i.filter_sync_guard.get() {
                        i.set_log_filter(filter);
                    }
                }
            });
        }

        // Copy filtered Activity Log
        {
            let iw = Rc::downgrade(&inner);
            copy_log_btn.connect_clicked(move |btn| {
                let Some(i) = iw.upgrade() else {
                    return;
                };
                let filter = i.log_filter.get();
                let text = i
                    .entries
                    .borrow()
                    .iter()
                    .filter(|e| filter.matches(e))
                    .map(format_entry_plain_line)
                    .collect::<Vec<_>>()
                    .join("\n");
                if !text.is_empty() {
                    btn.clipboard().set_text(&text);
                }
            });
        }

        // Clear log button inside subbar
        {
            let iw = Rc::downgrade(&inner);
            clear_log_btn.connect_clicked(move |_| {
                if let Some(i) = iw.upgrade() {
                    i.clear_log();
                }
            });
        }

        // Sync folder toggle
        {
            let iw = Rc::downgrade(&inner);
            sync_cwd_btn.connect_toggled(move |b| {
                let Some(i) = iw.upgrade() else {
                    return;
                };
                if i.sync_btn_guard.get() {
                    return;
                }
                let on = b.is_active();
                i.sync_cwd_enabled.set(on);
                (i.callbacks.on_sync_cwd_toggled)(on);
                if on {
                    let dir = i.last_start_dir.borrow().clone();
                    i.sync_cwd_from_finder(&dir);
                }
            });
        }

        // Insert selected paths button
        {
            let iw = Rc::downgrade(&inner);
            insert_sel_btn.connect_clicked(move |_| {
                let Some(i) = iw.upgrade() else {
                    return;
                };
                let paths = (i.callbacks.on_request_selected_paths)();
                if paths.is_empty() {
                    return;
                }
                let dir = i.last_start_dir.borrow().clone();
                i.ensure_started(&dir);
                if i.mode.get() == TerminalPaneMode::Log {
                    i.set_mode(TerminalPaneMode::Split, true);
                }
                let sess = i.session.borrow().clone();
                if let Some(s) = sess {
                    s.insert_paths(&paths);
                }
            });
        }

        // Header Clear button
        {
            let iw = Rc::downgrade(&inner);
            clear_btn.connect_clicked(move |_| {
                let Some(i) = iw.upgrade() else {
                    return;
                };
                match i.mode.get() {
                    TerminalPaneMode::Shell => {
                        if let Some(ref s) = *i.session.borrow() {
                            s.clear_screen();
                        }
                    }
                    TerminalPaneMode::Log => {
                        i.clear_log();
                    }
                    TerminalPaneMode::Split => {
                        if let Some(ref s) = *i.session.borrow() {
                            s.clear_screen();
                        }
                        i.clear_log();
                    }
                }
            });
        }

        // Pop-out to external ringo-terminal
        {
            let iw = Rc::downgrade(&inner);
            popout_btn.connect_clicked(move |_| {
                if let Some(i) = iw.upgrade() {
                    (i.callbacks.on_open_external)();
                }
            });
        }

        // Close button
        {
            let iw = Rc::downgrade(&inner);
            close_btn.connect_clicked(move |_| {
                if let Some(i) = iw.upgrade() {
                    (i.callbacks.on_close_requested)();
                }
            });
        }

        // Restart button (if shell exited)
        {
            let iw = Rc::downgrade(&inner);
            restart_btn.connect_clicked(move |_| {
                if let Some(i) = iw.upgrade() {
                    let dir = i.last_start_dir.borrow().clone();
                    i.spawn_shell(&dir);
                }
            });
        }

        Self { root, inner }
    }

    pub fn widget(&self) -> &gtk::Widget {
        self.root.upcast_ref()
    }

    pub fn ensure_started(&self, initial_dir: &Path) {
        self.inner.ensure_started(initial_dir);
    }

    pub fn focus_terminal(&self) {
        if self.inner.mode.get() == TerminalPaneMode::Log {
            return;
        }
        if let Some(ref s) = *self.inner.session.borrow() {
            s.widget.grab_focus();
        }
    }

    pub fn set_mode(&self, mode: TerminalPaneMode) {
        self.inner.set_mode(mode, true);
    }

    pub fn mode(&self) -> TerminalPaneMode {
        self.inner.mode.get()
    }

    pub fn set_split_percent(&self, pct: i32) {
        let clamped = clamp_split_percent(pct);
        self.inner.split_percent.set(clamped);
        if self.inner.mode.get() == TerminalPaneMode::Split {
            self.inner.apply_split_position();
        }
    }

    pub fn set_log_filter(&self, filter: LogFilter) {
        self.inner.set_log_filter(filter);
    }

    pub fn set_sync_cwd_enabled(&self, enabled: bool) {
        self.inner.sync_cwd_enabled.set(enabled);
        self.inner.sync_btn_guard.set(true);
        self.inner.sync_cwd_btn.set_active(enabled);
        self.inner.sync_btn_guard.set(false);
    }

    pub fn sync_cwd_from_finder(&self, dir: &Path) {
        self.inner.sync_cwd_from_finder(dir);
    }

    pub fn log_instant_op(
        &self,
        cmd: &str,
        args: &[String],
        target_path: Option<PathBuf>,
        ok: bool,
        detail: Option<&str>,
    ) {
        self.inner
            .log_instant_op(cmd, args, target_path, ok, detail);
    }

    pub fn log_nav_op(&self, dir: &Path, source: LogSource) {
        self.inner.log_nav_op(dir, source);
    }

    pub fn log_fs_change(&self, created: &[PathBuf], removed: &[PathBuf]) {
        self.inner.log_fs_change(created, removed);
    }

    pub fn begin_streaming_op(
        &self,
        op_id: u64,
        cmd: &str,
        args: &[String],
        target_path: Option<PathBuf>,
    ) {
        self.inner
            .begin_streaming_op(op_id, cmd, args, target_path);
    }

    pub fn update_streaming_op(&self, op_id: u64, progress: &OpProgress) {
        self.inner.update_streaming_op(op_id, progress);
    }

    pub fn finish_streaming_op(
        &self,
        op_id: u64,
        summary: &str,
        errors: &[String],
        cancelled: bool,
    ) {
        self.inner
            .finish_streaming_op(op_id, summary, errors, cancelled);
    }

    pub fn op_log_count(&self) -> usize {
        self.inner.entries.borrow().len()
    }

    pub fn visible_log_row_count(&self) -> usize {
        let mut count = 0usize;
        let mut child = self.inner.log_list.first_child();
        while let Some(w) = child {
            count += 1;
            child = w.next_sibling();
        }
        count
    }

    pub fn header_height(&self) -> i32 {
        self.inner.header.height()
    }

    pub fn body_height(&self) -> i32 {
        self.inner.split_paned.height()
    }

    pub fn shell_width(&self) -> i32 {
        self.inner.shell_container.width()
    }

    pub fn log_width(&self) -> i32 {
        self.inner.log_container.width()
    }

    pub fn is_shell_visible(&self) -> bool {
        self.inner.shell_container.is_visible()
    }

    pub fn is_log_visible(&self) -> bool {
        self.inner.log_container.is_visible()
    }

    pub fn has_split_open_class(&self) -> bool {
        self.inner.split_paned.has_css_class("split-open")
    }

    pub fn header_computes_vexpand(&self) -> bool {
        self.inner.header.compute_expand(gtk::Orientation::Vertical)
    }

    pub fn body_computes_vexpand(&self) -> bool {
        self.inner
            .split_paned
            .compute_expand(gtk::Orientation::Vertical)
    }

    pub fn has_live_session(&self) -> bool {
        self.inner.session.borrow().is_some()
    }

    pub fn terminate(&self) {
        if let Some(s) = self.inner.session.borrow_mut().take() {
            s.terminate();
            self.inner.shell_container.remove(&s.widget);
        }
    }
}

impl PaneInner {
    fn refresh_theme(&self) {
        let state = glass::read_theme_state();
        self.refresh_icons();

        // Live-update embedded terminal palette if spawned
        if let Some(ref s) = *self.session.borrow() {
            let cfg = compute_embedded_config(state.glass_tint);
            let pal = compute_embedded_palette(&cfg, state.dark);
            let mut st = s.state.borrow_mut();
            st.glass_tint = state.glass_tint;
            st.apply_config(&cfg);
            st.apply_palette(&pal);
            s.widget.queue_draw();
        }
    }

    fn refresh_glass_tint(&self, glass_tint: f64) {
        let t = if glass_tint.is_finite() {
            glass_tint.clamp(0.0, 1.0)
        } else {
            0.5
        };
        if let Some(ref s) = *self.session.borrow() {
            let cfg = compute_embedded_config(t);
            let mut st = s.state.borrow_mut();
            st.glass_tint = t;
            st.apply_config(&cfg);
            s.widget.queue_draw();
        }
    }

    fn refresh_icons(&self) {
        let dark = glass::read_theme_state().dark;
        let scale = self.grip_icon_box.scale_factor().max(1);
        let ink = glass::ink_color(dark);
        let muted = glass::muted_color(dark);

        while let Some(c) = self.grip_icon_box.first_child() {
            self.grip_icon_box.remove(&c);
        }
        self.grip_icon_box
            .append(&glass::vector_icon_picture(VectorIcon::Terminal, muted, 13, scale));

        self.popout_btn.set_child(Some(&glass::vector_icon_picture(
            VectorIcon::ArrowUpRight,
            ink,
            13,
            scale,
        )));
        self.close_btn.set_child(Some(&glass::vector_icon_picture(
            VectorIcon::Xmark,
            ink,
            12,
            scale,
        )));
    }

    fn apply_mode_layout(&self, mode: TerminalPaneMode) {
        self.mode_sync_guard.set(true);
        match mode {
            TerminalPaneMode::Shell => {
                self.split_paned.remove_css_class("split-open");
                self.shell_container.set_size_request(-1, -1);
                self.log_container.set_size_request(-1, -1);
                self.shell_container.set_visible(true);
                self.log_container.set_visible(false);
                self.mode_shell_btn.set_active(true);
            }
            TerminalPaneMode::Log => {
                self.split_paned.remove_css_class("split-open");
                self.shell_container.set_size_request(-1, -1);
                self.log_container.set_size_request(-1, -1);
                self.shell_container.set_visible(false);
                self.log_container.set_visible(true);
                self.mode_log_btn.set_active(true);
                self.scroll_log_to_end();
            }
            TerminalPaneMode::Split => {
                self.split_paned.add_css_class("split-open");
                self.shell_container
                    .set_size_request(MIN_SPLIT_PANE_WIDTH, -1);
                self.log_container
                    .set_size_request(MIN_SPLIT_PANE_WIDTH, -1);
                self.shell_container.set_visible(true);
                self.log_container.set_visible(true);
                self.mode_split_btn.set_active(true);
                self.scroll_log_to_end();
            }
        }
        self.mode_sync_guard.set(false);
    }

    fn apply_split_position(self: &Rc<Self>) {
        let total_w = self.split_paned.width();
        if total_w >= MIN_SPLIT_PANE_WIDTH * 2 {
            let pct = clamp_split_percent(self.split_percent.get());
            let target = (total_w * pct / 100)
                .clamp(MIN_SPLIT_PANE_WIDTH, total_w - MIN_SPLIT_PANE_WIDTH);
            self.split_pos_guard.set(true);
            self.split_paned.set_position(target);
            self.split_pos_guard.set(false);
        } else {
            let iw = Rc::downgrade(self);
            glib::idle_add_local_once(move || {
                if let Some(i) = iw.upgrade() {
                    if i.mode.get() != TerminalPaneMode::Split {
                        return;
                    }
                    let tw = i.split_paned.width();
                    if tw >= MIN_SPLIT_PANE_WIDTH * 2 {
                        let pct = clamp_split_percent(i.split_percent.get());
                        let target = (tw * pct / 100)
                            .clamp(MIN_SPLIT_PANE_WIDTH, tw - MIN_SPLIT_PANE_WIDTH);
                        i.split_pos_guard.set(true);
                        i.split_paned.set_position(target);
                        i.split_pos_guard.set(false);
                    }
                }
            });
        }
    }

    fn set_mode(self: &Rc<Self>, mode: TerminalPaneMode, notify: bool) {
        self.mode.set(mode);
        if matches!(mode, TerminalPaneMode::Shell | TerminalPaneMode::Split)
            && self.root_visible()
            && self.session.borrow().is_none()
        {
            let dir = self.last_start_dir.borrow().clone();
            self.spawn_shell(&dir);
        }
        self.apply_mode_layout(mode);
        if mode == TerminalPaneMode::Split {
            self.apply_split_position();
        }
        if notify {
            (self.callbacks.on_mode_changed)(mode);
        }
    }

    fn root_visible(&self) -> bool {
        self.header.is_mapped()
    }

    fn set_log_filter(self: &Rc<Self>, filter: LogFilter) {
        self.log_filter.set(filter);
        self.filter_sync_guard.set(true);
        match filter {
            LogFilter::All => self.filter_all_btn.set_active(true),
            LogFilter::FileOp => self.filter_ops_btn.set_active(true),
            LogFilter::Nav => self.filter_nav_btn.set_active(true),
            LogFilter::Error => self.filter_err_btn.set_active(true),
        }
        self.filter_sync_guard.set(false);
        self.rebuild_log_list();
    }

    fn ensure_started(self: &Rc<Self>, initial_dir: &Path) {
        if initial_dir.is_dir() {
            *self.last_start_dir.borrow_mut() = initial_dir.to_path_buf();
            self.cwd_label.set_text(&format_display_cwd(initial_dir));
        }
        if self.session.borrow().is_none() {
            let dir = self.last_start_dir.borrow().clone();
            self.spawn_shell(&dir);
        }
        if self.entries.borrow().is_empty() {
            let dir = self.last_start_dir.borrow().clone();
            self.push_entry(
                LogCategory::Terminal,
                LogSource::Cli,
                "shell".to_string(),
                vec![format_display_cwd(&dir)],
                Some(dir),
                LogStatus::Ok(tr("Ready").into_owned()),
            );
        }
        if self.mode.get() == TerminalPaneMode::Split {
            self.apply_split_position();
        }
        self.ensure_cwd_poller();
    }

    fn spawn_shell(self: &Rc<Self>, dir: &Path) {
        if let Some(prev) = self.session.borrow_mut().take() {
            prev.terminate();
            self.shell_container.remove(&prev.widget);
        }
        self.exited_bar.set_visible(false);

        let state = glass::read_theme_state();
        let cfg = compute_embedded_config(state.glass_tint);
        let pal = compute_embedded_palette(&cfg, state.dark);

        let shell_bin = detect_default_shell();
        let base = Path::new(&shell_bin)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("sh");
        let (command, is_fish) = if base == "fish" {
            (
                Some(vec![
                    shell_bin,
                    "-i".to_string(),
                    "-C".to_string(),
                    EMBEDDED_FISH_INIT.to_string(),
                ]),
                true,
            )
        } else {
            (None, false)
        };
        self.is_fish.set(is_fish);

        let work_dir = if dir.is_dir() {
            Some(dir.to_path_buf())
        } else {
            Some(user_dirs().home)
        };
        if let Some(ref wd) = work_dir {
            *self.last_shell_cwd.borrow_mut() = Some(wd.clone());
            *self.last_finder_synced_cwd.borrow_mut() = Some(wd.clone());
            self.cwd_label.set_text(&format_display_cwd(wd));
        }

        let iw_action = Rc::downgrade(self);
        let on_action: Rc<dyn Fn(&Action)> = Rc::new(move |action| {
            let Some(i) = iw_action.upgrade() else {
                return;
            };
            i.handle_terminal_action(action);
        });

        let on_focus: Rc<dyn Fn()> = Rc::new(|| {});

        let iw_title = Rc::downgrade(self);
        let on_title: Box<dyn Fn(&str)> = Box::new(move |title| {
            if let Some(raw_cmd) = title.strip_prefix(CLI_CMD_TITLE_PREFIX) {
                if !raw_cmd.starts_with(" cd '") {
                    let trimmed = raw_cmd.trim();
                    if !trimmed.is_empty() {
                        if let Some(i) = iw_title.upgrade() {
                            *i.pending_cli_cmd.borrow_mut() = Some(trimmed.to_string());
                        }
                    }
                }
            }
        });

        let iw_cwd = Rc::downgrade(self);
        let on_cwd: Box<dyn Fn(&str)> = Box::new(move |cwd_str| {
            if let Some(i) = iw_cwd.upgrade() {
                i.handle_shell_cwd(PathBuf::from(cwd_str));
            }
        });

        let iw_prompt = Rc::downgrade(self);
        let on_prompt_mark: Box<dyn Fn(PromptMarkKind, Option<i32>)> =
            Box::new(move |kind, exit_code| {
                if matches!(kind, PromptMarkKind::CommandEnd) {
                    if let Some(i) = iw_prompt.upgrade() {
                        let pending = i.pending_cli_cmd.borrow_mut().take();
                        if let Some(cmd_line) = pending {
                            let (cmd, args) = split_cli_cmd_preview(&cmd_line);
                            let cwd = i.last_shell_cwd.borrow().clone();
                            let code = exit_code.unwrap_or(0);
                            let (cat, status) = if code == 0 {
                                (LogCategory::Terminal, LogStatus::Ok("exit 0".to_string()))
                            } else {
                                (LogCategory::Error, LogStatus::Err(format!("exit {code}")))
                            };
                            i.push_entry(cat, LogSource::Cli, cmd, args, cwd, status);
                        }
                        (i.callbacks.on_command_finished)();
                    }
                }
            });

        let iw_exit = Rc::downgrade(self);
        let on_exit: Box<dyn Fn(Option<i32>)> = Box::new(move |_code| {
            if let Some(i) = iw_exit.upgrade() {
                if let Some(old) = i.session.borrow_mut().take() {
                    i.shell_container.remove(&old.widget);
                }
                i.exited_bar.set_visible(true);
                (i.callbacks.on_close_requested)();
            }
        });

        let opts = TerminalSessionOptions {
            extra_env: vec![("RINGO_FILES_TERMINAL".to_string(), "1".to_string())],
            on_prompt_mark: Some(on_prompt_mark),
            show_split_menu_items: false,
        };

        let session = TerminalSession::new_with_options(
            cfg,
            pal,
            state.glass_tint,
            work_dir,
            command,
            opts,
            on_action,
            on_focus,
            on_title,
            on_cwd,
            on_exit,
        );

        session.widget.set_hexpand(true);
        session.widget.set_vexpand(true);
        self.shell_container.append(&session.widget);
        *self.session.borrow_mut() = Some(session);
        self.ensure_cwd_poller();
    }

    fn handle_terminal_action(&self, action: &Action) {
        let Some(session) = self.session.borrow().clone() else {
            return;
        };
        match action {
            Action::CopyToClipboard => session.copy_selection(),
            Action::PasteFromClipboard => session.paste_clipboard(),
            Action::SelectAll => session.select_all(),
            Action::ClearScreen => session.clear_screen(),
            Action::IncreaseFontSize(d) => session.adjust_font_size(f64::from(*d)),
            Action::DecreaseFontSize(d) => session.adjust_font_size(-f64::from(*d)),
            Action::ResetFontSize => session.reset_font_size(),
            Action::ScrollPageUp => {
                let mut st = session.state.borrow_mut();
                let rows = st.terminal.rows() as isize;
                st.terminal.grid_mut().scroll_view(rows.max(1));
                session.widget.queue_draw();
            }
            Action::ScrollPageDown => {
                let mut st = session.state.borrow_mut();
                let rows = st.terminal.rows() as isize;
                st.terminal.grid_mut().scroll_view(-rows.max(1));
                session.widget.queue_draw();
            }
            Action::ScrollToTop => {
                let mut st = session.state.borrow_mut();
                let max = st.terminal.grid().max_scroll_offset();
                st.terminal.grid_mut().scroll_offset = max;
                session.widget.queue_draw();
            }
            Action::ScrollToBottom => {
                session
                    .state
                    .borrow_mut()
                    .terminal
                    .grid_mut()
                    .scroll_to_bottom();
                session.widget.queue_draw();
            }
            Action::JumpToPrompt(dir) => session.jump_to_prompt(*dir),
            Action::CloseSurface => (self.callbacks.on_close_requested)(),
            _ => {}
        }
    }

    fn handle_shell_cwd(self: &Rc<Self>, dir: PathBuf) {
        if !dir.is_dir() {
            return;
        }
        let changed = self
            .last_shell_cwd
            .borrow()
            .as_ref()
            .map(|prev| !paths_equal(prev, &dir))
            .unwrap_or(true);
        if !changed {
            return;
        }
        *self.last_shell_cwd.borrow_mut() = Some(dir.clone());
        self.cwd_label.set_text(&format_display_cwd(&dir));

        let is_echo = self
            .last_finder_synced_cwd
            .borrow()
            .as_ref()
            .is_some_and(|f| paths_equal(f, &dir));
        if is_echo {
            return;
        }
        self.log_nav_op(&dir, LogSource::Cli);
        if self.sync_cwd_enabled.get() {
            *self.last_finder_synced_cwd.borrow_mut() = Some(dir.clone());
            (self.callbacks.on_cwd_changed)(dir);
        }
    }

    fn ensure_cwd_poller(self: &Rc<Self>) {
        if self.cwd_poll_running.get() {
            return;
        }
        self.cwd_poll_running.set(true);
        let iw = Rc::downgrade(self);
        glib::timeout_add_local(Duration::from_millis(400), move || {
            let Some(i) = iw.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let sess_opt = i.session.borrow().clone();
            let Some(session) = sess_opt else {
                i.cwd_poll_running.set(false);
                return glib::ControlFlow::Break;
            };
            if i.sync_cwd_enabled.get() && i.shell_container.is_mapped() {
                let cwd = {
                    let st = session.state.borrow();
                    st.pty
                        .as_ref()
                        .and_then(|p| foreground_cwd(p.master_fd(), p.child_pid()))
                };
                if let Some(dir) = cwd {
                    i.handle_shell_cwd(dir);
                }
            }
            glib::ControlFlow::Continue
        });
    }

    fn sync_cwd_from_finder(&self, dir: &Path) {
        if !dir.is_dir() {
            return;
        }
        *self.last_start_dir.borrow_mut() = dir.to_path_buf();
        if !self.sync_cwd_enabled.get() {
            return;
        }
        let Some(session) = self.session.borrow().clone() else {
            self.cwd_label.set_text(&format_display_cwd(dir));
            return;
        };
        let same = self
            .last_shell_cwd
            .borrow()
            .as_ref()
            .is_some_and(|cur| paths_equal(cur, dir));
        if same {
            return;
        }
        if session.send_cd(dir) {
            *self.last_finder_synced_cwd.borrow_mut() = Some(dir.to_path_buf());
            *self.last_shell_cwd.borrow_mut() = Some(dir.to_path_buf());
            self.cwd_label.set_text(&format_display_cwd(dir));
        }
    }

    fn repaint_prompt(&self, session: &TerminalSession) {
        if self.is_fish.get() {
            let _ = session.send_signal(libc::SIGUSR1);
        } else {
            session.write_pty_bytes(b"\r");
        }
    }

    fn build_log_row(self: &Rc<Self>, entry: &OpLogEntry) -> (gtk::ListBoxRow, gtk::Label) {
        let row = gtk::ListBoxRow::new();
        row.add_css_class("finder-log-row");
        row.set_activatable(false);
        row.set_selectable(false);

        let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        hbox.set_hexpand(true);

        let ts_lbl = gtk::Label::new(Some(&format!("[{}]", entry.timestamp)));
        ts_lbl.add_css_class("finder-log-ts");
        ts_lbl.set_valign(gtk::Align::Center);

        let badge_lbl = gtk::Label::new(Some(entry.source.badge_text()));
        badge_lbl.add_css_class(entry.source.css_class());
        badge_lbl.set_valign(gtk::Align::Center);

        let cmd_lbl = gtk::Label::new(Some(&format!("$ {}", entry.cmd)));
        cmd_lbl.add_css_class("finder-log-cmd");
        cmd_lbl.set_valign(gtk::Align::Center);

        let full_cmd = format_op_command(&entry.cmd, &entry.args);
        let args_text = if entry.args.is_empty() {
            String::new()
        } else {
            full_cmd[entry.cmd.len()..].trim_start().to_string()
        };
        let args_lbl = gtk::Label::new(Some(&args_text));
        args_lbl.add_css_class("finder-log-args");
        args_lbl.set_xalign(0.0);
        args_lbl.set_hexpand(true);
        args_lbl.set_width_chars(0);
        args_lbl.set_ellipsize(pango::EllipsizeMode::Middle);
        args_lbl.set_valign(gtk::Align::Center);
        args_lbl.set_tooltip_text(Some(&full_cmd));

        let (st_text, st_cls) = status_label_and_class(&entry.status);
        let status_lbl = gtk::Label::new(Some(&st_text));
        status_lbl.add_css_class(st_cls);
        status_lbl.set_valign(gtk::Align::Center);
        status_lbl.set_ellipsize(pango::EllipsizeMode::End);
        status_lbl.set_max_width_chars(14);

        hbox.append(&ts_lbl);
        hbox.append(&badge_lbl);
        hbox.append(&cmd_lbl);
        hbox.append(&args_lbl);
        hbox.append(&status_lbl);

        if let Some(ref target) = entry.target_path {
            let reveal_btn = gtk::Button::from_icon_name("folder-open-symbolic");
            reveal_btn.add_css_class("finder-log-row-btn");
            reveal_btn.set_valign(gtk::Align::Center);
            reveal_btn.set_tooltip_text(Some(&tr("Show in Files(RS)")));
            let target_path = target.clone();
            let cb = Rc::clone(&self.callbacks.on_reveal_path);
            reveal_btn.connect_clicked(move |_| {
                cb(target_path.clone());
            });
            hbox.append(&reveal_btn);
        }

        let send_btn = gtk::Button::from_icon_name("utilities-terminal-symbolic");
        send_btn.add_css_class("finder-log-row-btn");
        send_btn.set_valign(gtk::Align::Center);
        send_btn.set_tooltip_text(Some(&tr("Send command to terminal")));
        {
            let iw = Rc::downgrade(self);
            let cmd_to_send = full_cmd.clone();
            send_btn.connect_clicked(move |_| {
                let Some(i) = iw.upgrade() else {
                    return;
                };
                let dir = i.last_start_dir.borrow().clone();
                i.ensure_started(&dir);
                if i.mode.get() == TerminalPaneMode::Log {
                    i.set_mode(TerminalPaneMode::Split, true);
                }
                let sess = i.session.borrow().clone();
                if let Some(s) = sess {
                    let payload = format!("{cmd_to_send} ");
                    s.state.borrow_mut().dirty_input = true;
                    s.write_pty_bytes(payload.as_bytes());
                    s.widget.grab_focus();
                }
            });
        }
        hbox.append(&send_btn);

        let copy_btn = gtk::Button::from_icon_name("edit-copy-symbolic");
        copy_btn.add_css_class("finder-log-row-btn");
        copy_btn.set_valign(gtk::Align::Center);
        copy_btn.set_tooltip_text(Some(&tr("Copy command")));
        copy_btn.connect_clicked(move |btn| {
            btn.clipboard().set_text(&full_cmd);
        });
        hbox.append(&copy_btn);

        row.set_child(Some(&hbox));
        (row, status_lbl)
    }

    fn update_log_empty_and_count(&self, visible_count: usize) {
        let total = self.entries.borrow().len();
        if self.log_filter.get() == LogFilter::All {
            self.log_count_label.set_text(&total.to_string());
        } else {
            self.log_count_label
                .set_text(&format!("{visible_count}/{total}"));
        }
        if visible_count == 0 {
            let msg = if total == 0 {
                tr("No activity logged yet")
            } else {
                tr("No matching log entries")
            };
            self.log_empty_title.set_text(&msg);
            self.log_stack.set_visible_child_name("empty");
        } else {
            self.log_stack.set_visible_child_name("list");
        }
    }

    fn rebuild_log_list(self: &Rc<Self>) {
        while let Some(child) = self.log_list.first_child() {
            self.log_list.remove(&child);
        }
        if let Some(ref mut st) = *self.active_streaming.borrow_mut() {
            st.status_label = None;
        }
        let filter = self.log_filter.get();
        let active_id = self.active_streaming.borrow().as_ref().map(|s| s.entry_id);
        let entries_snapshot: Vec<OpLogEntry> = self
            .entries
            .borrow()
            .iter()
            .filter(|e| filter.matches(e))
            .cloned()
            .collect();
        let mut updated_label = None;
        for entry in &entries_snapshot {
            let (row, status_lbl) = self.build_log_row(entry);
            if Some(entry.id) == active_id {
                updated_label = Some(status_lbl);
            }
            self.log_list.append(&row);
        }
        if let Some(lbl) = updated_label {
            if let Some(ref mut st) = *self.active_streaming.borrow_mut() {
                st.status_label = Some(lbl);
            }
        }
        self.update_log_empty_and_count(entries_snapshot.len());
        self.scroll_log_to_end();
    }

    fn push_entry(
        self: &Rc<Self>,
        category: LogCategory,
        source: LogSource,
        cmd: String,
        args: Vec<String>,
        target_path: Option<PathBuf>,
        status: LogStatus,
    ) -> (u64, Option<gtk::Label>) {
        let id = self.next_entry_id.get();
        self.next_entry_id.set(id.wrapping_add(1).max(1));
        let entry = OpLogEntry {
            id,
            timestamp: now_hms(),
            category,
            source,
            cmd,
            args,
            target_path,
            status,
        };
        let evicted = {
            let mut guard = self.entries.borrow_mut();
            guard.push(entry.clone());
            if guard.len() > MAX_LOG_ENTRIES {
                Some(guard.remove(0))
            } else {
                None
            }
        };
        let filter = self.log_filter.get();
        if let Some(ref ev) = evicted {
            if filter.matches(ev) {
                if let Some(first) = self.log_list.first_child() {
                    self.log_list.remove(&first);
                }
            }
        }
        let mut status_label_out = None;
        if filter.matches(&entry) {
            let (row, lbl) = self.build_log_row(&entry);
            status_label_out = Some(lbl);
            self.log_list.append(&row);
        }
        let visible_count = self
            .entries
            .borrow()
            .iter()
            .filter(|e| filter.matches(e))
            .count();
        self.update_log_empty_and_count(visible_count);
        self.scroll_log_to_end();
        (id, status_label_out)
    }

    fn scroll_log_to_end(&self) {
        let scroll_ref = self.log_scroll.downgrade();
        glib::idle_add_local_once(move || {
            if let Some(sw) = scroll_ref.upgrade() {
                let a = sw.vadjustment();
                let target = (a.upper() - a.page_size()).max(0.0);
                a.set_value(target);
            }
        });
    }

    fn log_instant_op(
        self: &Rc<Self>,
        cmd: &str,
        args: &[String],
        target_path: Option<PathBuf>,
        ok: bool,
        detail: Option<&str>,
    ) {
        let cat = if ok {
            LogCategory::FileOp
        } else {
            LogCategory::Error
        };
        let status = if ok {
            LogStatus::Ok(detail.unwrap_or("").to_string())
        } else {
            LogStatus::Err(detail.unwrap_or("").to_string())
        };
        self.push_entry(
            cat,
            LogSource::Gui,
            cmd.to_string(),
            args.to_vec(),
            target_path,
            status,
        );

        // Real-time echo into embedded interactive terminal (when idle & safe)
        if let Some(session) = self.session.borrow().clone() {
            if session.can_inject_inline() {
                let ts = now_hms();
                let cmd_str = format_op_command(cmd, args);
                let status_ansi = if ok {
                    let msg = detail.filter(|d| !d.is_empty()).unwrap_or("OK");
                    format!("\x1b[32m✓ {msg}\x1b[0m")
                } else {
                    let msg = detail.filter(|d| !d.is_empty()).unwrap_or("Error");
                    format!("\x1b[31m✗ {msg}\x1b[0m")
                };
                let args_ansi = if args.is_empty() {
                    String::new()
                } else {
                    shorten_inline(&cmd_str[cmd.len()..], 90)
                };
                let line = format!(
                    "\r\x1b[2K\x1b[90m[{ts}]\x1b[0m \x1b[1;36m$ {cmd}\x1b[0m{args_ansi}  {status_ansi}\r\n"
                );
                session.feed_local_bytes(line.as_bytes());
                self.repaint_prompt(&session);
            }
        }
    }

    fn log_nav_op(self: &Rc<Self>, dir: &Path, source: LogSource) {
        if !dir.is_dir() {
            return;
        }
        let dup = self
            .last_nav_logged_cwd
            .borrow()
            .as_ref()
            .is_some_and(|p| paths_equal(p, dir));
        if dup {
            return;
        }
        *self.last_nav_logged_cwd.borrow_mut() = Some(dir.to_path_buf());
        self.push_entry(
            LogCategory::Nav,
            source,
            "cd".to_string(),
            vec![format_display_cwd(dir)],
            Some(dir.to_path_buf()),
            LogStatus::Ok(String::new()),
        );
    }

    fn log_fs_change(self: &Rc<Self>, created: &[PathBuf], removed: &[PathBuf]) {
        for p in created.iter().take(12) {
            self.push_entry(
                LogCategory::FileOp,
                LogSource::Fs,
                tr("File created").into_owned(),
                vec![p.to_string_lossy().into_owned()],
                Some(p.clone()),
                LogStatus::Ok(String::new()),
            );
        }
        if created.len() > 12 {
            self.push_entry(
                LogCategory::FileOp,
                LogSource::Fs,
                tr("File created").into_owned(),
                vec![format!("+{} more", created.len() - 12)],
                created.first().cloned(),
                LogStatus::Ok(String::new()),
            );
        }
        for p in removed.iter().take(12) {
            self.push_entry(
                LogCategory::FileOp,
                LogSource::Fs,
                tr("File removed").into_owned(),
                vec![p.to_string_lossy().into_owned()],
                p.parent().map(Path::to_path_buf),
                LogStatus::Ok(String::new()),
            );
        }
        if removed.len() > 12 {
            self.push_entry(
                LogCategory::FileOp,
                LogSource::Fs,
                tr("File removed").into_owned(),
                vec![format!("+{} more", removed.len() - 12)],
                removed.first().and_then(|p| p.parent().map(Path::to_path_buf)),
                LogStatus::Ok(String::new()),
            );
        }
    }

    fn begin_streaming_op(
        self: &Rc<Self>,
        op_id: u64,
        cmd: &str,
        args: &[String],
        target_path: Option<PathBuf>,
    ) {
        let ts = now_hms();
        let cmd_str = format_op_command(cmd, args);
        let args_display = if args.is_empty() {
            String::new()
        } else {
            cmd_str[cmd.len()..].to_string()
        };

        let (entry_id, status_label) = self.push_entry(
            LogCategory::FileOp,
            LogSource::Gui,
            cmd.to_string(),
            args.to_vec(),
            target_path,
            LogStatus::Running(tr("Preparing…").into_owned()),
        );

        self.op_badge
            .set_text(&format!("{cmd} • {}", tr("Preparing…")));
        self.op_badge.set_visible(true);

        let mut inline_active = false;
        if let Some(session) = self.session.borrow().clone() {
            if session.can_inject_inline() {
                inline_active = true;
                let line = format!(
                    "\r\x1b[2K\x1b[90m[{ts}]\x1b[0m \x1b[1;36m$ {cmd}\x1b[0m{}  \x1b[33m...\x1b[0m",
                    shorten_inline(&args_display, 72)
                );
                session.feed_local_bytes(line.as_bytes());
            }
        }

        *self.active_streaming.borrow_mut() = Some(StreamingOpState {
            op_id,
            entry_id,
            cmd: cmd.to_string(),
            args_display,
            inline_active,
            last_inline_update: Instant::now(),
            status_label,
        });
    }

    fn update_streaming_op(&self, op_id: u64, progress: &OpProgress) {
        let mut guard = self.active_streaming.borrow_mut();
        let Some(ref mut st) = *guard else {
            return;
        };
        if st.op_id != op_id {
            return;
        }
        let (frac, detail) = progress_summary_text(progress);
        let bar = format_progress_bar(frac, 10);
        let badge_txt = format!("{} {bar} {}", st.cmd, shorten_inline(&detail, 24));
        self.op_badge.set_text(&badge_txt);
        self.op_badge.set_visible(true);

        if st.last_inline_update.elapsed() < INLINE_THROTTLE {
            return;
        }
        st.last_inline_update = Instant::now();

        let status_txt = format!("{bar} {detail}");
        if let Some(entry) = self
            .entries
            .borrow_mut()
            .iter_mut()
            .find(|e| e.id == st.entry_id)
        {
            entry.status = LogStatus::Running(status_txt.clone());
        }
        if let Some(ref lbl) = st.status_label {
            lbl.set_text(&status_txt);
        }

        if st.inline_active {
            if let Some(session) = self.session.borrow().clone() {
                if session.can_inject_inline() {
                    let ts = now_hms();
                    let line = format!(
                        "\r\x1b[2K\x1b[90m[{ts}]\x1b[0m \x1b[1;36m$ {}\x1b[0m{}  \x1b[33m{bar} {}\x1b[0m",
                        st.cmd,
                        shorten_inline(&st.args_display, 48),
                        shorten_inline(&detail, 42)
                    );
                    session.feed_local_bytes(line.as_bytes());
                } else {
                    st.inline_active = false;
                }
            } else {
                st.inline_active = false;
            }
        }
    }

    fn finish_streaming_op(
        self: &Rc<Self>,
        op_id: u64,
        summary: &str,
        errors: &[String],
        cancelled: bool,
    ) {
        let state = {
            let mut guard = self.active_streaming.borrow_mut();
            if guard.as_ref().is_some_and(|s| s.op_id == op_id) {
                guard.take()
            } else {
                None
            }
        };
        self.op_badge.set_visible(false);

        let ts = now_hms();
        let has_err = !errors.is_empty();
        let (new_status, new_cat, status_ansi) = if has_err {
            let msg = format!("{summary} ({})", errors.join("; "));
            let ansi = format!("\x1b[31m✗ {}\x1b[0m", shorten_inline(&msg, 72));
            (LogStatus::Err(msg), LogCategory::Error, ansi)
        } else if cancelled {
            let ansi = format!("\x1b[33m• {}\x1b[0m", tr("Cancelled"));
            (LogStatus::Cancelled, LogCategory::FileOp, ansi)
        } else {
            let ansi = format!("\x1b[32m✓ {summary}\x1b[0m");
            (
                LogStatus::Ok(summary.to_string()),
                LogCategory::FileOp,
                ansi,
            )
        };

        if let Some(st) = state {
            if let Some(entry) = self
                .entries
                .borrow_mut()
                .iter_mut()
                .find(|e| e.id == st.entry_id)
            {
                entry.status = new_status.clone();
                entry.category = new_cat;
            }
            if let Some(ref lbl) = st.status_label {
                let (txt, cls) = status_label_and_class(&new_status);
                lbl.set_text(&txt);
                lbl.remove_css_class("finder-log-status-run");
                lbl.remove_css_class("finder-log-status-ok");
                lbl.remove_css_class("finder-log-status-err");
                lbl.add_css_class(cls);
            }
            // If error filter is active and a streaming op just failed, rebuild to show it.
            if self.log_filter.get() == LogFilter::Error && has_err {
                self.rebuild_log_list();
            }

            if st.inline_active {
                if let Some(session) = self.session.borrow().clone() {
                    if session.can_inject_inline() {
                        let line = format!(
                            "\r\x1b[2K\x1b[90m[{ts}]\x1b[0m \x1b[1;36m$ {}\x1b[0m{}  {status_ansi}\r\n",
                            st.cmd,
                            shorten_inline(&st.args_display, 64)
                        );
                        session.feed_local_bytes(line.as_bytes());
                        self.repaint_prompt(&session);
                    }
                }
            }
        }
    }

    fn clear_log(&self) {
        self.entries.borrow_mut().clear();
        while let Some(child) = self.log_list.first_child() {
            self.log_list.remove(&child);
        }
        if let Some(ref mut st) = *self.active_streaming.borrow_mut() {
            st.status_label = None;
        }
        self.update_log_empty_and_count(0);
    }
}

fn split_cli_cmd_preview(line: &str) -> (String, Vec<String>) {
    let trimmed = line.trim();
    if let Some((cmd, rest)) = trimmed.split_once(char::is_whitespace) {
        let rest = rest.trim();
        let args = if rest.is_empty() {
            Vec::new()
        } else {
            vec![rest.to_string()]
        };
        (cmd.to_string(), args)
    } else {
        (trimmed.to_string(), Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_escape_path_handles_spaces_quotes_and_cjk() {
        assert_eq!(shell_escape_path("/tmp/simple.txt"), "/tmp/simple.txt");
        assert_eq!(shell_escape_path("/tmp/my file.txt"), "'/tmp/my file.txt'");
        assert_eq!(shell_escape_path("/tmp/it's.txt"), "'/tmp/it'\\''s.txt'");
        assert_eq!(shell_escape_path("/home/takeshi/書類"), "/home/takeshi/書類");
        assert_eq!(
            shell_escape_path("/tmp/日本語 ファイル"),
            "'/tmp/日本語 ファイル'"
        );
    }

    #[test]
    fn format_op_command_joins_escaped_args() {
        let cmd = format_op_command(
            "mv",
            &["/tmp/a b.txt".to_string(), "/tmp/dest/".to_string()],
        );
        assert_eq!(cmd, "mv '/tmp/a b.txt' /tmp/dest/");
        assert_eq!(format_op_command("trash-empty", &[]), "trash-empty");
    }

    #[test]
    fn format_progress_bar_clamps_bounds() {
        assert_eq!(format_progress_bar(-0.5, 10), "[░░░░░░░░░░]");
        assert_eq!(format_progress_bar(0.0, 10), "[░░░░░░░░░░]");
        assert_eq!(format_progress_bar(0.5, 10), "[█████░░░░░]");
        assert_eq!(format_progress_bar(1.0, 10), "[██████████]");
        assert_eq!(format_progress_bar(2.5, 10), "[██████████]");
        assert_eq!(format_progress_bar(f64::NAN, 10), "[░░░░░░░░░░]");
    }

    #[test]
    fn clamp_terminal_height_respects_bounds() {
        assert_eq!(clamp_terminal_height(50, 600), MIN_TERMINAL_HEIGHT);
        assert_eq!(clamp_terminal_height(240, 600), 240);
        assert_eq!(clamp_terminal_height(550, 600), 600 - MIN_FILES_HEIGHT);
        assert_eq!(clamp_terminal_height(200, 150), MIN_TERMINAL_HEIGHT);
    }

    #[test]
    fn mode_and_split_percent_round_trip() {
        assert_eq!(TerminalPaneMode::from_pref("shell"), TerminalPaneMode::Shell);
        assert_eq!(TerminalPaneMode::from_pref("LOG"), TerminalPaneMode::Log);
        assert_eq!(TerminalPaneMode::from_pref("split"), TerminalPaneMode::Split);
        assert_eq!(TerminalPaneMode::from_pref("unknown"), TerminalPaneMode::Shell);
        assert_eq!(TerminalPaneMode::Shell.as_pref(), "shell");
        assert_eq!(TerminalPaneMode::Log.as_pref(), "log");
        assert_eq!(TerminalPaneMode::Split.as_pref(), "split");

        assert_eq!(clamp_split_percent(10), 25);
        assert_eq!(clamp_split_percent(56), 56);
        assert_eq!(clamp_split_percent(95), 75);
    }

    #[test]
    fn log_filter_and_plain_line_formatting() {
        let e_op = OpLogEntry {
            id: 1,
            timestamp: "08:00:00".to_string(),
            category: LogCategory::FileOp,
            source: LogSource::Gui,
            cmd: "mv".to_string(),
            args: vec!["/tmp/a b".to_string(), "/tmp/c".to_string()],
            target_path: Some(PathBuf::from("/tmp/c")),
            status: LogStatus::Ok("OK".to_string()),
        };
        let e_nav = OpLogEntry {
            id: 2,
            timestamp: "08:00:01".to_string(),
            category: LogCategory::Nav,
            source: LogSource::Cli,
            cmd: "cd".to_string(),
            args: vec!["~/Documents".to_string()],
            target_path: Some(PathBuf::from("/home/takeshi/Documents")),
            status: LogStatus::Ok(String::new()),
        };
        let e_err = OpLogEntry {
            id: 3,
            timestamp: "08:00:02".to_string(),
            category: LogCategory::Terminal,
            source: LogSource::Cli,
            cmd: "ls".to_string(),
            args: vec!["/missing".to_string()],
            target_path: None,
            status: LogStatus::Err("exit 2".to_string()),
        };

        assert!(LogFilter::All.matches(&e_op));
        assert!(LogFilter::All.matches(&e_nav));
        assert!(LogFilter::All.matches(&e_err));

        assert!(LogFilter::FileOp.matches(&e_op));
        assert!(!LogFilter::FileOp.matches(&e_nav));
        assert!(!LogFilter::FileOp.matches(&e_err));

        assert!(LogFilter::Nav.matches(&e_nav));
        assert!(!LogFilter::Nav.matches(&e_op));

        assert!(LogFilter::Error.matches(&e_err));
        assert!(!LogFilter::Error.matches(&e_op));

        assert_eq!(
            format_entry_plain_line(&e_op),
            "[08:00:00] [GUI] $ mv '/tmp/a b' /tmp/c  ✓ OK"
        );
        assert_eq!(
            format_entry_plain_line(&e_err),
            "[08:00:02] [CLI] $ ls /missing  ✗ exit 2"
        );
    }

    #[test]
    fn embedded_terminal_overlay_alpha_clamps_and_scales_with_tint() {
        assert_eq!(embedded_terminal_overlay_alpha(-1.0), 0.24);
        assert_eq!(embedded_terminal_overlay_alpha(0.0), 0.24);
        assert_eq!(embedded_terminal_overlay_alpha(0.5), 0.36);
        assert_eq!(embedded_terminal_overlay_alpha(1.0), 0.48);
        assert_eq!(embedded_terminal_overlay_alpha(2.0), 0.48);
        assert_eq!(embedded_terminal_overlay_alpha(f64::NAN), 0.36);
    }

    #[test]
    fn apply_embedded_glass_opacity_overrides_sync_when_enabled() {
        let mut cfg = Config::default();
        assert!(cfg.ringo_glass_tint_sync);
        apply_embedded_glass_opacity(&mut cfg, 0.25);
        assert!(!cfg.ringo_glass_tint_sync);
        assert!((cfg.background_opacity - 0.30).abs() < 1e-9);

        let mut opaque_cfg = Config::default();
        opaque_cfg.background_opacity = 1.0;
        apply_embedded_glass_opacity(&mut opaque_cfg, 0.0);
        assert!(opaque_cfg.ringo_glass_tint_sync);
        assert!((opaque_cfg.background_opacity - 1.0).abs() < 1e-9);

        let mut manual_cfg = Config::default();
        manual_cfg.ringo_glass_tint_sync = false;
        manual_cfg.background_opacity = 0.75;
        apply_embedded_glass_opacity(&mut manual_cfg, 0.0);
        assert!(!manual_cfg.ringo_glass_tint_sync);
        assert!((manual_cfg.background_opacity - 0.75).abs() < 1e-9);
    }
}
