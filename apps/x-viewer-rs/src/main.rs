//! GTK4 + libadwaita + WebKitGTK 6.0 multi-column X Viewer (`org.nixos.XViewer`).

mod compose;
mod cookies;
mod core;
mod presentation;
mod style;

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::process::ExitCode;
use std::rc::Rc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use serde::{Deserialize, Serialize};
use webkit6::prelude::*;

use compose::{
    ComposeController, build_x_webview, install_webview_guards, is_ignorable_load_error,
};
use cookies::connect_cookies;
use core::{
    Settings, custom_url, is_x_url, load_settings, parse_web_url, save_settings, user_data_dir,
};
use presentation::{install_presentation_script, select_home_tab_script};

const APP_ID: &str = "org.nixos.XViewer";
const DEFAULT_NOTICE: &str =
    "ログイン・ログアウトは「おすすめ」列で行ってください。ログイン状態は他の列にも共有されます。";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AppMode {
    Normal,
    SmokeTest,
    LiveCheck,
}

impl AppMode {
    fn is_test(self) -> bool {
        !matches!(self, Self::Normal)
    }
}

struct PaneUi {
    container: gtk::Box,
    body_overlay: gtk::Overlay,
    progress_bar: gtk::ProgressBar,
    placeholder_box: gtk::Box,
    placeholder_spinner: gtk::Spinner,
    recovery_box: gtk::Box,
    recovery_label: gtk::Label,
    status_label: gtk::Label,
    back_btn: gtk::Button,
    view: RefCell<Option<webkit6::WebView>>,
    epoch: Rc<Cell<u64>>,
    failed: Rc<Cell<bool>>,
    tab_timer: Rc<RefCell<Option<glib::SourceId>>>,
    unresponsive_timer: Rc<RefCell<Option<glib::SourceId>>>,
    recover_timer: Rc<RefCell<Option<glib::SourceId>>>,
    crash_times: Rc<RefCell<Vec<Instant>>>,
    last_x_uri: Rc<RefCell<Option<String>>>,
    tab_initialized: Rc<Cell<bool>>,
}

struct AppState {
    user_data: PathBuf,
    settings_file: PathBuf,
    settings: RefCell<Settings>,
    notice_label: gtk::Label,
    custom_row: gtk::Box,
    custom_entry: gtk::Entry,
    col_buttons: Vec<(usize, gtk::Button)>,
    columns_box: gtk::Box,
    panes: Vec<PaneUi>,
    sessions: Vec<webkit6::NetworkSession>,
    compose: ComposeController,
    focused_pane: Cell<usize>,
    open_external: Rc<dyn Fn(&str)>,
    mode: AppMode,
    closing: Cell<bool>,
}

impl AppState {
    fn save(&self) {
        let s = self.settings.borrow().clone();
        let _ = save_settings(&self.settings_file, &s);
    }

    fn target_url(&self, index: usize) -> String {
        if index == 2 {
            self.settings.borrow().custom_url.clone()
        } else {
            "https://x.com/home".to_string()
        }
    }

    fn set_notice(&self, msg: &str, is_error: bool) {
        let text = if msg.is_empty() { DEFAULT_NOTICE } else { msg };
        self.notice_label.set_text(text);
        if is_error && !msg.is_empty() {
            self.notice_label.add_css_class("xviewer-notice-error");
        } else {
            self.notice_label.remove_css_class("xviewer-notice-error");
        }
    }

    fn set_pane_status(&self, index: usize, status: &str) {
        if let Some(pane) = self.panes.get(index) {
            pane.status_label.set_text(status);
        }
    }

    fn pane_view(&self, index: usize) -> Option<webkit6::WebView> {
        self.panes
            .get(index)
            .and_then(|pane| pane.view.borrow().clone())
    }

    fn cancel_pane_timers(pane: &PaneUi) {
        if let Some(id) = pane.tab_timer.borrow_mut().take() {
            id.remove();
        }
        if let Some(id) = pane.unresponsive_timer.borrow_mut().take() {
            id.remove();
        }
        if let Some(id) = pane.recover_timer.borrow_mut().take() {
            id.remove();
        }
    }

    fn show_recovery(pane: &PaneUi, msg: &str) {
        pane.recovery_label.set_text(msg);
        pane.recovery_box.set_visible(true);
    }

    fn hide_recovery(pane: &PaneUi) {
        pane.recovery_box.set_visible(false);
    }

    fn load_pane(&self, index: usize, value: &str) {
        if !is_x_url(value) {
            return;
        }
        if let Some(view) = self.pane_view(index) {
            view.load_uri(value);
        }
    }

    fn reload_pane(self: &Rc<Self>, index: usize, reset_tab: bool, force_restart: bool) {
        let Some(pane) = self.panes.get(index) else {
            return;
        };
        Self::cancel_pane_timers(pane);
        Self::hide_recovery(pane);
        pane.failed.set(false);
        if reset_tab {
            pane.tab_initialized.set(false);
        }
        let Some(view) = self.pane_view(index) else {
            self.ensure_pane_view(index);
            return;
        };
        let uri = if reset_tab {
            self.target_url(index)
        } else if let Some(cur) = view.uri().map(|g| g.to_string()).filter(|u| is_x_url(u)) {
            cur
        } else if let Some(last) = pane.last_x_uri.borrow().clone().filter(|u| is_x_url(u)) {
            last
        } else {
            self.target_url(index)
        };
        self.set_pane_status(index, "読み込み中…");
        if force_restart || !view.is_web_process_responsive() {
            view.terminate_web_process();
            view.load_uri(&uri);
        } else if reset_tab {
            view.load_uri(&uri);
        } else {
            view.reload();
        }
    }

    fn ensure_pane_view(self: &Rc<Self>, index: usize) {
        let Some(pane) = self.panes.get(index) else {
            return;
        };
        if pane.view.borrow().is_some() {
            return;
        }
        Self::cancel_pane_timers(pane);
        Self::hide_recovery(pane);
        pane.failed.set(false);
        pane.back_btn.set_sensitive(false);
        pane.progress_bar.set_visible(false);
        pane.placeholder_spinner.set_spinning(true);
        pane.placeholder_box.set_visible(true);
        self.set_pane_status(index, "読み込み中…");

        let view = build_x_webview(&self.sessions[index]);
        pane.body_overlay.set_child(Some(&view));
        *pane.view.borrow_mut() = Some(view.clone());

        let st_focus = Rc::clone(self);
        let focus_ctrl = gtk::EventControllerFocus::new();
        focus_ctrl.connect_enter(move |_| st_focus.focused_pane.set(index));
        view.add_controller(focus_ctrl);

        let ext_c = Rc::clone(&self.open_external);
        install_webview_guards(
            &view,
            move |wv, uri| {
                wv.load_uri(uri);
            },
            move |uri| ext_c(uri),
        );

        let st_load = Rc::clone(self);
        view.connect_load_changed(move |wv, event| {
            let Some(p) = st_load.panes.get(index) else {
                return;
            };
            p.back_btn.set_sensitive(wv.can_go_back());
            match event {
                webkit6::LoadEvent::Started => {
                    p.failed.set(false);
                    Self::hide_recovery(p);
                    p.progress_bar.set_fraction(0.1);
                    p.progress_bar.set_visible(true);
                    st_load.set_pane_status(index, "読み込み中…");
                }
                webkit6::LoadEvent::Committed => {
                    p.placeholder_spinner.set_spinning(false);
                    p.placeholder_box.set_visible(false);
                    if let Some(u) = wv.uri().map(|g| g.to_string()).filter(|u| is_x_url(u)) {
                        *p.last_x_uri.borrow_mut() = Some(u);
                    }
                    st_load.apply_presentation(index);
                    st_load.schedule_tab(index);
                }
                webkit6::LoadEvent::Finished => {
                    p.progress_bar.set_visible(false);
                    if !p.failed.get() {
                        p.placeholder_spinner.set_spinning(false);
                        p.placeholder_box.set_visible(false);
                        st_load.set_pane_status(index, "Xのページを表示中");
                        st_load.apply_presentation(index);
                        st_load.schedule_tab(index);
                    }
                }
                _ => {}
            }
        });

        let st_uri = Rc::clone(self);
        view.connect_uri_notify(move |wv| {
            if let Some(p) = st_uri.panes.get(index) {
                p.back_btn.set_sensitive(wv.can_go_back());
                if let Some(u) = wv.uri().map(|g| g.to_string()).filter(|u| is_x_url(u)) {
                    *p.last_x_uri.borrow_mut() = Some(u);
                }
            }
            st_uri.apply_presentation(index);
            st_uri.schedule_tab(index);
        });

        let st_prog = Rc::clone(self);
        view.connect_estimated_load_progress_notify(move |wv| {
            let Some(p) = st_prog.panes.get(index) else {
                return;
            };
            let frac = wv.estimated_load_progress();
            if wv.is_loading() && frac < 1.0 {
                p.progress_bar.set_fraction(frac.clamp(0.05, 0.99));
                p.progress_bar.set_visible(true);
            } else {
                p.progress_bar.set_visible(false);
            }
        });

        let st_resp = Rc::clone(self);
        view.connect_is_web_process_responsive_notify(move |wv| {
            let Some(p) = st_resp.panes.get(index) else {
                return;
            };
            if let Some(id) = p.unresponsive_timer.borrow_mut().take() {
                id.remove();
            }
            if wv.is_web_process_responsive() {
                if !p.failed.get() {
                    Self::hide_recovery(p);
                    st_resp.set_pane_status(index, "Xのページを表示中");
                }
            } else {
                st_resp.set_pane_status(index, "応答がありません…");
                let weak = Rc::downgrade(&st_resp);
                let epoch = p.epoch.get();
                let sid = glib::timeout_add_local_once(Duration::from_secs(8), move || {
                    let Some(st) = weak.upgrade() else {
                        return;
                    };
                    let Some(pane) = st.panes.get(index) else {
                        return;
                    };
                    *pane.unresponsive_timer.borrow_mut() = None;
                    if st.closing.get() || pane.epoch.get() != epoch {
                        return;
                    }
                    if let Some(v) = st.pane_view(index) {
                        if !v.is_web_process_responsive() {
                            st.set_pane_status(index, "ページが応答していません");
                            Self::show_recovery(
                                pane,
                                "この列の応答が停止しました。再読み込みで復帰できます。",
                            );
                        }
                    }
                });
                *p.unresponsive_timer.borrow_mut() = Some(sid);
            }
        });

        let st_fail = Rc::clone(self);
        view.connect_load_failed(move |_, _, _, err| {
            if is_ignorable_load_error(err) {
                return true;
            }
            if let Some(p) = st_fail.panes.get(index) {
                p.failed.set(true);
                p.progress_bar.set_visible(false);
                p.placeholder_spinner.set_spinning(false);
                p.placeholder_box.set_visible(false);
                Self::show_recovery(
                    p,
                    "ページを読み込めませんでした。「再読み込み」で再試行できます。",
                );
            }
            st_fail.set_pane_status(index, "接続できません。↻で再試行してください");
            true
        });

        let st_gone = Rc::clone(self);
        view.connect_web_process_terminated(move |_, reason| {
            if reason == webkit6::WebProcessTerminationReason::TerminatedByApi {
                return;
            }
            let Some(p) = st_gone.panes.get(index) else {
                return;
            };
            p.tab_initialized.set(false);
            p.progress_bar.set_visible(false);
            p.placeholder_spinner.set_spinning(false);
            p.placeholder_box.set_visible(false);
            if let Some(id) = p.unresponsive_timer.borrow_mut().take() {
                id.remove();
            }
            if let Some(id) = p.tab_timer.borrow_mut().take() {
                id.remove();
            }
            if let Some(id) = p.recover_timer.borrow_mut().take() {
                id.remove();
            }

            let now = Instant::now();
            let recent_crashes = {
                let mut times = p.crash_times.borrow_mut();
                times.retain(|t| now.saturating_duration_since(*t) < Duration::from_secs(30));
                times.push(now);
                times.len()
            };

            if recent_crashes <= 2 && !st_gone.closing.get() {
                st_gone.set_pane_status(index, "ページが停止したため再読み込み中…");
                let weak = Rc::downgrade(&st_gone);
                let epoch = p.epoch.get();
                let sid = glib::timeout_add_local_once(Duration::from_millis(600), move || {
                    let Some(st) = weak.upgrade() else {
                        return;
                    };
                    let Some(pane) = st.panes.get(index) else {
                        return;
                    };
                    *pane.recover_timer.borrow_mut() = None;
                    if st.closing.get() || pane.epoch.get() != epoch {
                        return;
                    }
                    let uri = pane
                        .last_x_uri
                        .borrow()
                        .clone()
                        .filter(|u| is_x_url(u))
                        .unwrap_or_else(|| st.target_url(index));
                    st.load_pane(index, &uri);
                });
                *p.recover_timer.borrow_mut() = Some(sid);
            } else {
                st_gone.set_pane_status(index, "ページが停止しました");
                Self::show_recovery(
                    p,
                    "この列の表示が繰り返し停止しました。「再読み込み」で再開してください。",
                );
            }
        });

        if self.mode != AppMode::SmokeTest {
            view.load_uri(&self.target_url(index));
        }
    }

    fn destroy_pane_view(&self, index: usize) {
        let Some(pane) = self.panes.get(index) else {
            return;
        };
        Self::cancel_pane_timers(pane);
        Self::hide_recovery(pane);
        pane.epoch.set(pane.epoch.get().wrapping_add(1));
        pane.failed.set(false);
        pane.tab_initialized.set(false);
        pane.back_btn.set_sensitive(false);
        pane.progress_bar.set_visible(false);
        pane.body_overlay.set_child(gtk::Widget::NONE);
        *pane.view.borrow_mut() = None;
        pane.placeholder_spinner.set_spinning(true);
        pane.placeholder_box.set_visible(true);
        pane.container.set_visible(false);
    }

    fn set_columns(self: &Rc<Self>, count: usize) {
        if !matches!(count, 1 | 2 | 3) {
            return;
        }
        self.settings.borrow_mut().columns = count;
        for index in 0..self.panes.len() {
            if index < count {
                self.panes[index].container.set_visible(true);
                self.ensure_pane_view(index);
            } else {
                self.destroy_pane_view(index);
            }
        }
        for (btn_count, btn) in &self.col_buttons {
            if *btn_count == count {
                btn.add_css_class("xviewer-btn-active");
            } else {
                btn.remove_css_class("xviewer-btn-active");
            }
        }
        self.custom_row.set_visible(false);
        self.save();
    }

    fn submit_custom(self: &Rc<Self>) {
        let text = self.custom_entry.text().to_string();
        match custom_url(&text) {
            Ok(url) => {
                self.settings.borrow_mut().custom_url = url.clone();
                self.custom_entry.set_text(&url);
                self.set_notice("", false);
                let cur_cols = self.settings.borrow().columns;
                if cur_cols < 3 {
                    self.set_columns(3);
                }
                self.custom_row.set_visible(false);
                self.save();
                if self.mode != AppMode::SmokeTest {
                    self.load_pane(2, &url);
                }
            }
            Err(err) => {
                self.set_notice(&err, true);
            }
        }
    }

    fn apply_presentation(self: &Rc<Self>, index: usize) {
        let Some(view) = self.pane_view(index) else {
            return;
        };
        let Some(uri) = view.uri() else {
            return;
        };
        if !is_x_url(uri.as_str()) {
            return;
        }
        let script = install_presentation_script("timeline");
        view.evaluate_javascript(&script, None, None, gio::Cancellable::NONE, |_| {});
    }

    fn schedule_tab(self: &Rc<Self>, index: usize) {
        if index > 1 || self.mode == AppMode::SmokeTest {
            return;
        }
        let Some(pane) = self.panes.get(index) else {
            return;
        };
        if pane.tab_initialized.get() || self.closing.get() {
            return;
        }
        if let Some(id) = pane.tab_timer.borrow_mut().take() {
            id.remove();
        }
        let epoch = pane.epoch.get().wrapping_add(1);
        pane.epoch.set(epoch);
        let attempts = Rc::new(Cell::new(0usize));
        let clicks = Rc::new(Cell::new(0usize));

        Self::queue_tab_attempt(self, index, epoch, attempts, clicks, 300);
    }

    fn queue_tab_attempt(
        st: &Rc<Self>,
        index: usize,
        epoch: u64,
        attempts: Rc<Cell<usize>>,
        clicks: Rc<Cell<usize>>,
        delay_ms: u64,
    ) {
        let weak = Rc::downgrade(st);
        let sid = glib::timeout_add_local_once(Duration::from_millis(delay_ms), move || {
            let Some(st) = weak.upgrade() else {
                return;
            };
            let Some(pane) = st.panes.get(index) else {
                return;
            };
            *pane.tab_timer.borrow_mut() = None;
            if st.closing.get() || pane.tab_initialized.get() || pane.epoch.get() != epoch {
                return;
            }
            let Some(view) = st.pane_view(index) else {
                return;
            };
            if !view.is_web_process_responsive() {
                return;
            }
            let Some(uri_g) = view.uri() else {
                return;
            };
            let Some(parsed) = parse_web_url(uri_g.as_str()) else {
                return;
            };
            if !is_x_url(uri_g.as_str()) {
                return;
            }
            let path = parsed.path().trim_end_matches('/');
            if path != "/home" {
                let status = if path.is_empty()
                    || path.contains("login")
                    || path.contains("flow")
                    || path.contains("onboarding")
                {
                    if index == 0 {
                        "ここからXにログインしてください"
                    } else {
                        "おすすめ列でログインしてください"
                    }
                } else {
                    "Xのページを表示中"
                };
                st.set_pane_status(index, status);
                return;
            }

            let script = select_home_tab_script(index);
            let st_c = Rc::clone(&st);
            let attempts_c = Rc::clone(&attempts);
            let clicks_c = Rc::clone(&clicks);
            view.evaluate_javascript(&script, None, None, gio::Cancellable::NONE, move |res| {
                if st_c.closing.get() || st_c.panes[index].epoch.get() != epoch {
                    return;
                }
                let outcome = match res {
                    Ok(val) => val.to_str().to_string(),
                    Err(_) => "waiting".to_string(),
                };
                match outcome.as_str() {
                    "selected" => {
                        st_c.panes[index].tab_initialized.set(true);
                        st_c.set_pane_status(index, "Xのページを表示中");
                    }
                    "page" => {}
                    _ => {
                        if outcome == "clicked" {
                            clicks_c.set(clicks_c.get() + 1);
                        }
                        attempts_c.set(attempts_c.get() + 1);
                        if attempts_c.get() >= 40 || clicks_c.get() >= 4 {
                            st_c.set_pane_status(
                                index,
                                "タブを確認できません。X上で選択するか再読み込みしてください",
                            );
                        } else {
                            Self::queue_tab_attempt(
                                &st_c,
                                index,
                                epoch,
                                attempts_c,
                                clicks_c,
                                500,
                            );
                        }
                    }
                }
            });
        });
        *st.panes[index].tab_timer.borrow_mut() = Some(sid);
    }
}

fn column_meta(index: usize) -> (&'static str, &'static str, &'static str) {
    match index {
        0 => ("おすすめ", "dot-blue", "おすすめに戻る"),
        1 => ("フォロー中", "dot-green", "フォロー中に戻る"),
        _ => ("カスタム", "dot-purple", "指定したページに戻る"),
    }
}

struct PaneButtons {
    back_btn: gtk::Button,
    home_btn: gtk::Button,
    reload_btn: gtk::Button,
    ext_btn: gtk::Button,
    recovery_btn: gtk::Button,
}

fn make_pane_icon_btn(icon_name: &str, tooltip: &str) -> gtk::Button {
    let btn = gtk::Button::from_icon_name(icon_name);
    btn.add_css_class("flat");
    btn.add_css_class("circular");
    btn.add_css_class("xviewer-icon-btn");
    btn.set_tooltip_text(Some(tooltip));
    btn
}

fn build_pane_widget(index: usize) -> (PaneUi, PaneButtons) {
    let (title_text, dot_class, home_tip) = column_meta(index);

    let container = gtk::Box::new(gtk::Orientation::Vertical, 0);
    container.set_hexpand(true);
    container.set_vexpand(true);
    container.add_css_class("xviewer-column");

    let heading = gtk::Grid::new();
    heading.set_column_spacing(8);
    heading.set_row_spacing(1);
    heading.add_css_class("xviewer-col-heading");

    let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    dot.set_halign(gtk::Align::Start);
    dot.set_valign(gtk::Align::Center);
    dot.add_css_class("xviewer-dot");
    dot.add_css_class(dot_class);
    heading.attach(&dot, 0, 0, 1, 1);

    let title = gtk::Label::new(Some(title_text));
    title.set_xalign(0.0);
    title.set_hexpand(true);
    title.set_valign(gtk::Align::Center);
    title.add_css_class("xviewer-col-title");
    heading.attach(&title, 1, 0, 1, 1);

    let status_label = gtk::Label::new(Some("読み込み中…"));
    status_label.set_xalign(0.0);
    status_label.set_hexpand(true);
    status_label.set_valign(gtk::Align::Center);
    status_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    status_label.add_css_class("xviewer-col-status");
    heading.attach(&status_label, 1, 1, 1, 1);

    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    actions.set_valign(gtk::Align::Center);

    let back_btn = make_pane_icon_btn("go-previous-symbolic", "戻る (Alt+←)");
    back_btn.set_sensitive(false);
    actions.append(&back_btn);

    let home_btn = make_pane_icon_btn("go-home-symbolic", home_tip);
    actions.append(&home_btn);

    let reload_btn = make_pane_icon_btn("view-refresh-symbolic", "再読み込み (Ctrl+R)");
    actions.append(&reload_btn);

    let ext_btn = make_pane_icon_btn("adw-external-link-symbolic", "ブラウザーで開く");
    actions.append(&ext_btn);

    heading.attach(&actions, 2, 0, 1, 2);
    container.append(&heading);

    let body_overlay = gtk::Overlay::new();
    body_overlay.set_hexpand(true);
    body_overlay.set_vexpand(true);

    let progress_bar = gtk::ProgressBar::new();
    progress_bar.add_css_class("xviewer-progress");
    progress_bar.set_hexpand(true);
    progress_bar.set_valign(gtk::Align::Start);
    progress_bar.set_can_target(false);
    progress_bar.set_visible(false);
    body_overlay.add_overlay(&progress_bar);

    let placeholder_box = gtk::Box::new(gtk::Orientation::Vertical, 10);
    placeholder_box.set_hexpand(true);
    placeholder_box.set_vexpand(true);
    placeholder_box.set_can_target(false);
    placeholder_box.add_css_class("xviewer-placeholder-box");

    let placeholder_inner = gtk::Box::new(gtk::Orientation::Vertical, 10);
    placeholder_inner.set_halign(gtk::Align::Center);
    placeholder_inner.set_valign(gtk::Align::Center);
    placeholder_inner.set_vexpand(true);

    let placeholder_spinner = gtk::Spinner::new();
    placeholder_spinner.set_size_request(28, 28);
    placeholder_spinner.set_spinning(true);
    placeholder_inner.append(&placeholder_spinner);

    let placeholder_lbl = gtk::Label::new(Some("Xを読み込み中…"));
    placeholder_lbl.set_halign(gtk::Align::Center);
    placeholder_lbl.add_css_class("xviewer-placeholder");
    placeholder_inner.append(&placeholder_lbl);
    placeholder_box.append(&placeholder_inner);
    body_overlay.add_overlay(&placeholder_box);

    let recovery_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    recovery_box.set_hexpand(true);
    recovery_box.set_vexpand(true);
    recovery_box.set_visible(false);
    recovery_box.add_css_class("xviewer-recovery-backdrop");

    let recovery_card = gtk::Box::new(gtk::Orientation::Vertical, 10);
    recovery_card.set_halign(gtk::Align::Center);
    recovery_card.set_valign(gtk::Align::Center);
    recovery_card.set_vexpand(true);
    recovery_card.add_css_class("xviewer-recovery-card");

    let recovery_icon = gtk::Image::from_icon_name("dialog-warning-symbolic");
    recovery_icon.set_pixel_size(32);
    recovery_card.append(&recovery_icon);

    let recovery_title = gtk::Label::new(Some("ページを表示できません"));
    recovery_title.add_css_class("xviewer-recovery-title");
    recovery_card.append(&recovery_title);

    let recovery_label = gtk::Label::new(Some("再読み込みで再開できます。"));
    recovery_label.set_wrap(true);
    recovery_label.set_max_width_chars(34);
    recovery_label.set_justify(gtk::Justification::Center);
    recovery_label.add_css_class("xviewer-recovery-sub");
    recovery_card.append(&recovery_label);

    let recovery_btn = gtk::Button::with_label("再読み込み");
    recovery_btn.add_css_class("suggested-action");
    recovery_btn.add_css_class("pill");
    recovery_btn.add_css_class("xviewer-btn");
    recovery_btn.set_halign(gtk::Align::Center);
    recovery_card.append(&recovery_btn);

    recovery_box.append(&recovery_card);
    body_overlay.add_overlay(&recovery_box);

    container.append(&body_overlay);

    let pane = PaneUi {
        container,
        body_overlay,
        progress_bar,
        placeholder_box,
        placeholder_spinner,
        recovery_box,
        recovery_label,
        status_label,
        back_btn: back_btn.clone(),
        view: RefCell::new(None),
        epoch: Rc::new(Cell::new(0)),
        failed: Rc::new(Cell::new(false)),
        tab_timer: Rc::new(RefCell::new(None)),
        unresponsive_timer: Rc::new(RefCell::new(None)),
        recover_timer: Rc::new(RefCell::new(None)),
        crash_times: Rc::new(RefCell::new(Vec::new())),
        last_x_uri: Rc::new(RefCell::new(None)),
        tab_initialized: Rc::new(Cell::new(false)),
    };
    let btns = PaneButtons {
        back_btn,
        home_btn,
        reload_btn,
        ext_btn,
        recovery_btn,
    };
    (pane, btns)
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct LiveDomProbe {
    host: String,
    path: String,
    text_len: usize,
    has_login_or_content: bool,
    unsupported: bool,
}

#[derive(Debug, Clone, Serialize)]
struct LiveColumnReport {
    index: usize,
    ok: bool,
    failed: bool,
    loading: bool,
    uri: String,
    dom: Option<LiveDomProbe>,
}

const LIVE_PROBE_JS: &str = r#"JSON.stringify((() => {
  const text = (document.body && document.body.innerText) ? document.body.innerText : '';
  const hasLoginOrContent = !!document.querySelector('input[autocomplete~="username"], input[name="username_or_email"], input[name="text"], input[type="password"], [data-testid="loginButton"], [data-testid="primaryColumn"], main')
    || /ログイン|サインイン|Sign in|Log in|アカウント|Happening now|話題を検索|Explore/i.test(text);
  const unsupported = /browser is no longer supported|このブラウザは現在サポートされていません/i.test(text);
  return {
    host: location.hostname || '',
    path: location.pathname || '',
    text_len: text.trim().length,
    has_login_or_content: hasLoginOrContent,
    unsupported: unsupported
  };
})())"#;

fn schedule_live_check(
    state: &Rc<AppState>,
    win: &adw::ApplicationWindow,
    ext_calls: &Rc<Cell<usize>>,
    test_ok: &Rc<Cell<bool>>,
    deadline: Instant,
) {
    let st = Rc::clone(state);
    let win_c = win.clone();
    let ext_c = Rc::clone(ext_calls);
    let ok_c = Rc::clone(test_ok);

    glib::timeout_add_local_once(Duration::from_millis(500), move || {
        if st.closing.get() {
            return;
        }
        let reports: Rc<RefCell<Vec<Option<LiveColumnReport>>>> =
            Rc::new(RefCell::new(vec![None, None, None]));
        let pending = Rc::new(Cell::new(3usize));

        for idx in 0..3 {
            let st_p = Rc::clone(&st);
            let win_p = win_c.clone();
            let ext_p = Rc::clone(&ext_c);
            let ok_p = Rc::clone(&ok_c);
            let reports_c = Rc::clone(&reports);
            let pending_c = Rc::clone(&pending);

            let finalize = move || {
                let left = pending_c.get().saturating_sub(1);
                pending_c.set(left);
                if left > 0 {
                    return;
                }
                let cols: Vec<LiveColumnReport> = reports_c
                    .borrow()
                    .iter()
                    .enumerate()
                    .map(|(i, item)| {
                        item.clone().unwrap_or(LiveColumnReport {
                            index: i,
                            ok: false,
                            failed: true,
                            loading: true,
                            uri: String::new(),
                            dom: None,
                        })
                    })
                    .collect();
                let all_cols_ok = cols.iter().all(|c| c.ok);
                let layout_ok =
                    !st_p.custom_row.is_visible() && st_p.columns_box.is_homogeneous();
                let ext_n = ext_p.get();
                let all_ok = all_cols_ok && layout_ok && ext_n == 0;
                if all_ok || Instant::now() >= deadline {
                    let report = serde_json::json!({
                        "ok": all_ok,
                        "external_calls": ext_n,
                        "custom_row_hidden": !st_p.custom_row.is_visible(),
                        "homogeneous": st_p.columns_box.is_homogeneous(),
                        "columns": cols,
                    });
                    println!(
                        "{}",
                        serde_json::to_string(&report).unwrap_or_else(|_| "{}".to_string())
                    );
                    ok_p.set(all_ok);
                    win_p.close();
                } else {
                    schedule_live_check(&st_p, &win_p, &ext_p, &ok_p, deadline);
                }
            };

            let failed = st.panes[idx].failed.get();
            let Some(view) = st.pane_view(idx) else {
                reports.borrow_mut()[idx] = Some(LiveColumnReport {
                    index: idx,
                    ok: false,
                    failed: true,
                    loading: false,
                    uri: String::new(),
                    dom: None,
                });
                finalize();
                continue;
            };
            let uri = view.uri().map(|g| g.to_string()).unwrap_or_default();
            let loading = view.is_loading();
            let reports_r = Rc::clone(&reports);
            let finalize_r = finalize.clone();
            view.evaluate_javascript(
                LIVE_PROBE_JS,
                None,
                None,
                gio::Cancellable::NONE,
                move |res| {
                    let dom = res
                        .ok()
                        .and_then(|val| serde_json::from_str::<LiveDomProbe>(val.to_str().as_str()).ok());
                    let col_ok = !failed
                        && !loading
                        && is_x_url(&uri)
                        && dom.as_ref().is_some_and(|d| {
                            !d.unsupported
                                && (d.text_len > 80 || d.has_login_or_content)
                                && d.has_login_or_content
                                && (d.host == "x.com" || d.host == "twitter.com")
                        });
                    reports_r.borrow_mut()[idx] = Some(LiveColumnReport {
                        index: idx,
                        ok: col_ok,
                        failed,
                        loading,
                        uri,
                        dom,
                    });
                    finalize_r();
                },
            );
        }
    });
}

fn wire_ui(app: &adw::Application, mode: AppMode, test_ok: Rc<Cell<bool>>) {
    let user_data = match user_data_dir(mode.is_test()) {
        Ok(dir) => dir,
        Err(err) => {
            eprintln!("x-viewer: {err}");
            return;
        }
    };
    let settings_file = user_data.join("settings.json");
    let settings = load_settings(&settings_file);

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("X ビューアー")
        .default_width(settings.width)
        .default_height(settings.height)
        .build();
    window.set_size_request(800, 600);
    window.add_css_class("xviewer-root");

    let display = WidgetExt::display(&window);
    style::install_styles(&display);

    let header = adw::HeaderBar::new();
    header.add_css_class("xviewer-headerbar");

    let brand_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    brand_box.set_valign(gtk::Align::Center);
    brand_box.append(&style::build_brand_icon());
    let brand_title = gtk::Label::new(Some("X ビューアー"));
    brand_title.add_css_class("xviewer-brand-title");
    brand_box.append(&brand_title);
    header.pack_start(&brand_box);

    let segment_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    segment_box.set_valign(gtk::Align::Center);
    segment_box.add_css_class("linked");
    segment_box.add_css_class("xviewer-segment");

    let mut col_buttons = Vec::new();
    for count in [1usize, 2, 3] {
        let btn = gtk::Button::with_label(&format!("{count}列"));
        btn.add_css_class("xviewer-seg-btn");
        btn.set_tooltip_text(Some(&format!("{count}列表示に切り替え (Ctrl+{count})")));
        segment_box.append(&btn);
        col_buttons.push((count, btn));
    }
    header.set_title_widget(Some(&segment_box));

    let post_content = adw::ButtonContent::builder()
        .icon_name("document-edit-symbolic")
        .label("投稿")
        .build();
    let post_btn = gtk::Button::builder().child(&post_content).build();
    post_btn.add_css_class("suggested-action");
    post_btn.add_css_class("pill");
    post_btn.add_css_class("xviewer-compose-btn");
    post_btn.set_tooltip_text(Some("新しいポストを作成 (Ctrl+Enter)"));
    header.pack_end(&post_btn);

    let reload_all_btn = gtk::Button::from_icon_name("view-refresh-symbolic");
    reload_all_btn.add_css_class("flat");
    reload_all_btn.set_tooltip_text(Some("すべての列を再読み込み"));
    header.pack_end(&reload_all_btn);

    let custom_toggle_btn = gtk::Button::from_icon_name("system-search-symbolic");
    custom_toggle_btn.add_css_class("flat");
    custom_toggle_btn.set_tooltip_text(Some("3列目のURL・検索を指定"));
    header.pack_end(&custom_toggle_btn);

    let custom_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    custom_row.add_css_class("xviewer-custom-row");
    custom_row.set_visible(false);

    let custom_lbl = gtk::Label::new(Some("3列目"));
    custom_lbl.add_css_class("xviewer-custom-label");
    custom_row.append(&custom_lbl);

    let custom_entry = gtk::Entry::new();
    custom_entry.set_hexpand(true);
    custom_entry.set_max_length(2048);
    custom_entry.set_placeholder_text(Some("XのリストURL / @ユーザー名 / 検索語"));
    custom_entry.set_text(&settings.custom_url);
    custom_entry.add_css_class("xviewer-entry");
    custom_row.append(&custom_entry);

    let open_btn = gtk::Button::with_label("開く");
    open_btn.add_css_class("suggested-action");
    open_btn.add_css_class("pill");
    open_btn.add_css_class("xviewer-btn");
    custom_row.append(&open_btn);

    let columns_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    columns_box.set_homogeneous(true);
    columns_box.set_hexpand(true);
    columns_box.set_vexpand(true);
    columns_box.add_css_class("xviewer-columns");

    let sessions = cookies::create_sessions(&user_data);
    let mut panes = Vec::with_capacity(3);
    let mut pane_buttons = Vec::with_capacity(3);
    for index in 0..3 {
        let (pane, btns) = build_pane_widget(index);
        columns_box.append(&pane.container);
        panes.push(pane);
        pane_buttons.push(btns);
    }

    let status_bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    status_bar.add_css_class("xviewer-statusbar");
    let notice_label = gtk::Label::new(Some(DEFAULT_NOTICE));
    notice_label.set_xalign(0.0);
    notice_label.set_hexpand(true);
    notice_label.set_valign(gtk::Align::Center);
    notice_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    notice_label.add_css_class("xviewer-notice");
    status_bar.append(&notice_label);

    let toolbar_view = adw::ToolbarView::builder()
        .top_bar_style(adw::ToolbarStyle::Flat)
        .bottom_bar_style(adw::ToolbarStyle::Flat)
        .build();
    toolbar_view.add_top_bar(&header);
    toolbar_view.add_top_bar(&custom_row);
    toolbar_view.set_content(Some(&columns_box));
    toolbar_view.add_bottom_bar(&status_bar);
    window.set_content(Some(&toolbar_view));

    let ext_calls = Rc::new(Cell::new(0usize));
    let notice_for_ext = notice_label.clone();
    let ext_calls_c = Rc::clone(&ext_calls);
    let open_external: Rc<dyn Fn(&str)> = Rc::new(move |value: &str| {
        if let Some(parsed) = parse_web_url(value) {
            ext_calls_c.set(ext_calls_c.get() + 1);
            if mode.is_test() {
                return;
            }
            if gio::AppInfo::launch_default_for_uri(
                parsed.as_str(),
                None::<&gio::AppLaunchContext>,
            )
            .is_err()
            {
                notice_for_ext.set_text("リンクをブラウザーで開けませんでした。");
                notice_for_ext.add_css_class("xviewer-notice-error");
            }
        }
    });

    let initial_cols = settings.columns;
    let state = Rc::new(AppState {
        user_data,
        settings_file,
        settings: RefCell::new(settings),
        notice_label,
        custom_row,
        custom_entry: custom_entry.clone(),
        col_buttons,
        columns_box,
        panes,
        sessions: sessions.clone(),
        compose: ComposeController::new(),
        focused_pane: Cell::new(0),
        open_external: Rc::clone(&open_external),
        mode,
        closing: Cell::new(false),
    });

    for (index, btns) in pane_buttons.into_iter().enumerate() {
        {
            let st = Rc::clone(&state);
            btns.back_btn.connect_clicked(move |_| {
                if let Some(v) = st.pane_view(index) {
                    if v.can_go_back() {
                        v.go_back();
                    }
                }
            });
        }
        {
            let st = Rc::clone(&state);
            btns.home_btn.connect_clicked(move |_| {
                st.reload_pane(index, true, false);
            });
        }
        {
            let st = Rc::clone(&state);
            btns.reload_btn.connect_clicked(move |_| {
                st.reload_pane(index, false, false);
            });
        }
        {
            let st = Rc::clone(&state);
            btns.ext_btn.connect_clicked(move |_| {
                if let Some(v) = st.pane_view(index) {
                    if let Some(u) = v.uri() {
                        (st.open_external)(u.as_str());
                    }
                }
            });
        }
        {
            let st = Rc::clone(&state);
            btns.recovery_btn.connect_clicked(move |_| {
                if let Some(pane) = st.panes.get(index) {
                    pane.crash_times.borrow_mut().clear();
                }
                st.reload_pane(index, false, true);
            });
        }
    }

    for &(count, ref btn) in &state.col_buttons {
        let st = Rc::clone(&state);
        btn.connect_clicked(move |_| st.set_columns(count));
    }

    {
        let st = Rc::clone(&state);
        custom_toggle_btn.connect_clicked(move |_| {
            let next = !st.custom_row.is_visible();
            st.custom_row.set_visible(next);
            if next {
                st.custom_entry.grab_focus();
            }
        });
    }

    {
        let st = Rc::clone(&state);
        reload_all_btn.connect_clicked(move |_| {
            let count = st.settings.borrow().columns;
            for idx in 0..count {
                st.reload_pane(idx, false, false);
            }
        });
    }

    {
        let st = Rc::clone(&state);
        let win_c = window.clone();
        post_btn.connect_clicked(move |_| {
            st.compose.open(
                &win_c,
                &st.sessions[0],
                Rc::clone(&st.open_external),
                st.mode == AppMode::SmokeTest,
            );
        });
    }

    {
        let st = Rc::clone(&state);
        open_btn.connect_clicked(move |_| st.submit_custom());
    }
    {
        let st = Rc::clone(&state);
        custom_entry.connect_activate(move |_| st.submit_custom());
    }

    let key_ctrl = gtk::EventControllerKey::new();
    key_ctrl.set_propagation_phase(gtk::PropagationPhase::Capture);
    {
        let st = Rc::clone(&state);
        let win_c = window.clone();
        key_ctrl.connect_key_pressed(move |_, key, _, mods| {
            let is_ctrl = mods.contains(gtk::gdk::ModifierType::CONTROL_MASK);
            let is_alt = mods.contains(gtk::gdk::ModifierType::ALT_MASK);
            if is_ctrl {
                match key {
                    gtk::gdk::Key::_1 => {
                        st.set_columns(1);
                        return glib::Propagation::Stop;
                    }
                    gtk::gdk::Key::_2 => {
                        st.set_columns(2);
                        return glib::Propagation::Stop;
                    }
                    gtk::gdk::Key::_3 => {
                        st.set_columns(3);
                        return glib::Propagation::Stop;
                    }
                    gtk::gdk::Key::Return | gtk::gdk::Key::KP_Enter => {
                        st.compose.open(
                            &win_c,
                            &st.sessions[0],
                            Rc::clone(&st.open_external),
                            st.mode == AppMode::SmokeTest,
                        );
                        return glib::Propagation::Stop;
                    }
                    gtk::gdk::Key::r | gtk::gdk::Key::R => {
                        let idx = st.focused_pane.get().min(st.settings.borrow().columns - 1);
                        st.reload_pane(idx, false, false);
                        return glib::Propagation::Stop;
                    }
                    _ => {}
                }
            }
            if is_alt && key == gtk::gdk::Key::Left {
                let idx = st.focused_pane.get().min(st.settings.borrow().columns - 1);
                if let Some(v) = st.pane_view(idx) {
                    if v.can_go_back() {
                        v.go_back();
                        return glib::Propagation::Stop;
                    }
                }
            }
            glib::Propagation::Proceed
        });
    }
    window.add_controller(key_ctrl);

    let cookie_handle = Rc::new(RefCell::new(connect_cookies(
        sessions.clone(),
        {
            let st = Rc::clone(&state);
            move || {
                let count = st.settings.borrow().columns;
                for idx in 1..count {
                    if let Some(pane) = st.panes.get(idx) {
                        pane.tab_initialized.set(false);
                    }
                    st.load_pane(idx, &st.target_url(idx));
                }
                st.compose.reload_for_auth_change();
            }
        },
        {
            let st = Rc::clone(&state);
            move |_| {
                st.set_notice(
                    "ログイン状態の共有に失敗しました。アプリを再起動してください。",
                    true,
                );
            }
        },
    )));

    window.connect_close_request({
        let st = Rc::clone(&state);
        let ch = Rc::clone(&cookie_handle);
        move |win| {
            st.closing.set(true);
            for pane in &st.panes {
                AppState::cancel_pane_timers(pane);
            }
            if !win.is_maximized() {
                let (w, h) = (win.width(), win.height());
                if w >= 800 && h >= 600 {
                    let mut s = st.settings.borrow_mut();
                    s.width = w;
                    s.height = h;
                }
            }
            st.compose.close_if_open();
            ch.borrow_mut().stop();
            st.save();
            glib::Propagation::Proceed
        }
    });

    state.set_columns(initial_cols);
    window.present();

    match mode {
        AppMode::SmokeTest => {
            let st = Rc::clone(&state);
            let win_c = window.clone();
            let ok_c = Rc::clone(&test_ok);
            glib::idle_add_local_once(move || {
                st.set_columns(2);
                let destroyed_at_2 = st.panes[2].view.borrow().is_none()
                    && !st.panes[2].container.is_visible();
                st.set_columns(1);
                let destroyed_at_1 = st.panes[1].view.borrow().is_none()
                    && st.panes[2].view.borrow().is_none();
                st.set_columns(3);
                let restored_at_3 = st.panes[0].view.borrow().is_some()
                    && st.panes[1].view.borrow().is_some()
                    && st.panes[2].view.borrow().is_some();

                st.custom_entry.set_text("hatake716");
                st.submit_custom();
                let custom_hidden = !st.custom_row.is_visible();

                st.compose.open(
                    &win_c,
                    &st.sessions[0],
                    Rc::clone(&st.open_external),
                    true,
                );
                let compose_open = st.compose.is_open();
                st.compose.close_if_open();

                let persisted = load_settings(&st.settings_file);
                let ok = st.user_data.is_dir()
                    && st.columns_box.is_homogeneous()
                    && custom_hidden
                    && destroyed_at_2
                    && destroyed_at_1
                    && restored_at_3
                    && persisted.columns == 3
                    && persisted.custom_url == "https://x.com/hatake716"
                    && compose_open;
                ok_c.set(ok);
                win_c.close();
            });
        }
        AppMode::LiveCheck => {
            let deadline = Instant::now() + Duration::from_secs(35);
            schedule_live_check(&state, &window, &ext_calls, &test_ok, deadline);
        }
        AppMode::Normal => {}
    }
}

fn run_self_check() -> ExitCode {
    let bounds_ok =
        core::column_bounds(core::DEFAULT_WIDTH, core::DEFAULT_HEIGHT, core::DEFAULT_COLUMNS)
            .map(|b| b.len() == 3 && b[0].y == core::TOOLBAR_HEIGHT + core::COLUMN_HEADING_HEIGHT)
            .unwrap_or(false);
    let custom_ok = bounds_ok
        && custom_url("@hatake716").as_deref() == Ok("https://x.com/hatake716")
        && custom_url("x.com/i/lists/123").as_deref() == Ok("https://x.com/i/lists/123")
        && !is_x_url("https://evil.test/");
    let summary = serde_json::json!({
        "ok": custom_ok,
        "app": "x-viewer-rs",
        "app_id": APP_ID,
        "version": env!("CARGO_PKG_VERSION"),
        "columns_default": core::DEFAULT_COLUMNS,
        "default_custom_url": core::DEFAULT_CUSTOM_URL,
    });
    println!(
        "{}",
        serde_json::to_string(&summary).unwrap_or_else(|_| "{}".to_string())
    );
    if custom_ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("usage: x-viewer [--self-check] [--smoke-test] [--live-check]");
        return ExitCode::SUCCESS;
    }
    if args.iter().any(|a| a == "--self-check") {
        return run_self_check();
    }

    let mode = if args.iter().any(|a| a == "--live-check") {
        AppMode::LiveCheck
    } else if args.iter().any(|a| a == "--smoke-test") {
        AppMode::SmokeTest
    } else {
        AppMode::Normal
    };

    if mode.is_test()
        && std::env::var("X_VIEWER_TEST_DIR")
            .ok()
            .filter(|s| !s.is_empty())
            .is_none()
    {
        eprintln!("X_VIEWER_TEST_DIR is required");
        return ExitCode::from(1);
    }

    let mut flags = gio::ApplicationFlags::empty();
    let app_id = match mode {
        AppMode::Normal => APP_ID,
        AppMode::SmokeTest => {
            flags |= gio::ApplicationFlags::NON_UNIQUE;
            "org.nixos.XViewer.SmokeTest"
        }
        AppMode::LiveCheck => {
            flags |= gio::ApplicationFlags::NON_UNIQUE;
            "org.nixos.XViewer.LiveCheck"
        }
    };

    let app = adw::Application::builder()
        .application_id(app_id)
        .flags(flags)
        .build();
    let test_ok = Rc::new(Cell::new(!mode.is_test()));
    let test_ok_act = Rc::clone(&test_ok);

    app.connect_activate(move |app| {
        if let Some(win) = app.active_window() {
            win.unminimize();
            win.present();
            return;
        }
        wire_ui(app, mode, Rc::clone(&test_ok_act));
    });

    let code = app.run_with_args::<String>(&[]);
    if code.value() != 0 || !test_ok.get() {
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}
