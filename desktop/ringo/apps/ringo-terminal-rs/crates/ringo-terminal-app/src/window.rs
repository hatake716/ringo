//! Main `adw::ApplicationWindow` with Liquid Glass HeaderBar, integrated TabBar
//! (`macos-titlebar-style = tabs`), search overlay, Command Palette, and Terminal Inspector.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::time::Duration;

use adw::prelude::*;
use ringo_term_config::config::{default_config_home, main_config_path, SubtitleMode, TitlebarStyle};
use ringo_term_config::{
    resolve_sidebar_prefs, Action, Config, SplitDir, SplitFocus, TerminalPalette, UiState,
};
use ringo_term_widget::TerminalSessionOptions;
use ringo_vt::PromptMarkKind;

use crate::sidebar::{DirectorySidebar, SidebarCallbacks, MAX_SIDEBAR_WIDTH, MIN_SIDEBAR_WIDTH};
use crate::split::SplitNode;
use crate::surface::TerminalSession;
use crate::tabbar::{TabBarCallbacks, TerminalTabBar};
use crate::theme::ThemeCoordinator;

struct TabEntry {
    page: adw::TabPage,
    container: gtk::Box,
    root_split: RefCell<SplitNode>,
    active_session: RefCell<Rc<TerminalSession>>,
    zoomed: Cell<bool>,
}

fn terminate_session_safe(session: &TerminalSession) {
    if let Ok(mut st) = session.state.try_borrow_mut() {
        st.exit_cb = None;
        if let Some(ref mut pty) = st.pty {
            pty.terminate();
        }
    }
}

fn terminate_tab_sessions(tab: &TabEntry) {
    let mut sessions = Vec::new();
    tab.root_split.borrow().collect_sessions(&mut sessions);
    for s in sessions {
        terminate_session_safe(&s);
    }
}

pub struct TerminalWindow {
    pub window: adw::ApplicationWindow,
    app: adw::Application,
    theme: Rc<ThemeCoordinator>,
    tab_view: adw::TabView,
    tab_bar: Rc<TerminalTabBar>,
    tab_overview: adw::TabOverview,
    title_widget: adw::WindowTitle,
    search_revealer: gtk::Revealer,
    search_entry: gtk::SearchEntry,
    search_count: gtk::Label,
    search_case: gtk::ToggleButton,
    search_regex: gtk::ToggleButton,
    inspector_revealer: gtk::Revealer,
    inspector_body: gtk::Box,
    sidebar: Rc<DirectorySidebar>,
    sidebar_paned: gtk::Paned,
    sidebar_toggle_btn: gtk::ToggleButton,
    sidebar_visible: Cell<bool>,
    sidebar_width: Cell<i32>,
    sidebar_btn_guard: Cell<bool>,
    persist_state: bool,
    sidebar_cli_overridden: bool,
    sidebar_toggled_by_user: Cell<bool>,
    state_save_timer: RefCell<Option<glib::SourceId>>,
    last_observed_cwd: RefCell<Option<PathBuf>>,
    tabs: RefCell<Vec<Rc<TabEntry>>>,
}

impl TerminalWindow {
    pub fn new(
        app: &adw::Application,
        theme: Rc<ThemeCoordinator>,
        initial_cwd: Option<PathBuf>,
        initial_cmd: Option<Vec<String>>,
        persist_state: bool,
    ) -> Rc<Self> {
        let cfg = theme.config.borrow().clone();
        let saved_state = if persist_state {
            UiState::load_default()
        } else {
            UiState::default()
        };
        let sidebar_prefs = resolve_sidebar_prefs(&cfg, &saved_state);

        let base_w = cfg.window_width as i32 * 9;
        let total_w = if sidebar_prefs.visible {
            base_w + sidebar_prefs.width
        } else {
            base_w
        };

        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("ターミナル")
            .default_width(total_w.clamp(640, 1600))
            .default_height((cfg.window_height as i32 * 20).clamp(400, 960))
            .decorated(cfg.window_decoration)
            .build();
        window.add_css_class("ringo-terminal-window");

        if cfg.maximize {
            window.maximize();
        }
        if cfg.fullscreen {
            window.fullscreen();
        }

        let title_widget = adw::WindowTitle::new("ターミナル", "");
        let header = adw::HeaderBar::new();
        header.add_css_class("ringo-term-header");
        header.set_title_widget(Some(&title_widget));

        let sidebar_toggle_btn = gtk::ToggleButton::new();
        sidebar_toggle_btn.set_icon_name("sidebar-show-symbolic");
        sidebar_toggle_btn.set_active(sidebar_prefs.visible);
        sidebar_toggle_btn.set_can_focus(false);
        sidebar_toggle_btn.set_tooltip_text(Some("ディレクトリツリーを表示/非表示 (Ctrl+Shift+B)"));
        header.pack_start(&sidebar_toggle_btn);

        let new_tab_btn = gtk::Button::from_icon_name("tab-new-symbolic");
        new_tab_btn.set_tooltip_text(Some("新しいタブ (Ctrl+Shift+T)"));
        new_tab_btn.set_can_focus(false);
        header.pack_start(&new_tab_btn);

        let split_right_btn = gtk::Button::from_icon_name("view-dual-symbolic");
        split_right_btn.set_tooltip_text(Some("左右に分割 (Ctrl+Shift+O)"));
        split_right_btn.set_can_focus(false);
        header.pack_end(&split_right_btn);

        let split_down_btn = gtk::Button::from_icon_name("view-continuous-symbolic");
        split_down_btn.set_tooltip_text(Some("上下に分割 (Ctrl+Shift+E)"));
        split_down_btn.set_can_focus(false);
        header.pack_end(&split_down_btn);

        let search_btn = gtk::Button::from_icon_name("system-search-symbolic");
        search_btn.set_tooltip_text(Some("検索 (Ctrl+Shift+F)"));
        search_btn.set_can_focus(false);
        header.pack_end(&search_btn);

        let palette_btn = gtk::Button::from_icon_name("open-menu-symbolic");
        palette_btn.set_tooltip_text(Some("コマンドパレット (Ctrl+Shift+P)"));
        palette_btn.set_can_focus(false);
        header.pack_end(&palette_btn);

        let tab_view = adw::TabView::new();
        tab_view.set_hexpand(true);
        tab_view.set_vexpand(true);

        let win_slot: Rc<RefCell<Option<Weak<TerminalWindow>>>> = Rc::new(RefCell::new(None));
        let tab_bar = TerminalTabBar::new(
            &tab_view,
            cfg.titlebar_style != TitlebarStyle::Tabs,
            TabBarCallbacks {
                on_select_page: {
                    let tv = tab_view.clone();
                    Rc::new(move |page| {
                        tv.set_selected_page(&page);
                    })
                },
                on_close_page: {
                    let tv = tab_view.clone();
                    Rc::new(move |page| {
                        tv.close_page(&page);
                    })
                },
                on_close_other_pages: {
                    let tv = tab_view.clone();
                    Rc::new(move |page| {
                        tv.close_other_pages(&page);
                    })
                },
                on_new_tab: {
                    let slot = Rc::clone(&win_slot);
                    Rc::new(move || {
                        if let Some(w) = slot.borrow().as_ref().and_then(Weak::upgrade) {
                            w.perform_action(&Action::NewTab);
                        }
                    })
                },
            },
        );

        let tab_overview = adw::TabOverview::new();
        tab_overview.set_view(Some(&tab_view));
        tab_overview.set_enable_new_tab(true);

        // Search overlay bar
        let search_revealer = gtk::Revealer::new();
        search_revealer.set_transition_type(gtk::RevealerTransitionType::SlideDown);
        search_revealer.set_halign(gtk::Align::End);
        search_revealer.set_valign(gtk::Align::Start);

        let search_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        search_box.add_css_class("ringo-term-searchbar");
        let search_entry = gtk::SearchEntry::new();
        search_entry.set_placeholder_text(Some("検索..."));
        search_entry.set_width_chars(22);
        let search_count = gtk::Label::new(Some("0/0"));
        search_count.add_css_class("caption");
        search_count.add_css_class("dimmed");
        let search_case = gtk::ToggleButton::with_label("Aa");
        search_case.set_tooltip_text(Some("大文字・小文字を区別"));
        let search_regex = gtk::ToggleButton::with_label(".*");
        search_regex.set_tooltip_text(Some("正規表現"));
        let prev_btn = gtk::Button::from_icon_name("go-up-symbolic");
        let next_btn = gtk::Button::from_icon_name("go-down-symbolic");
        let close_search_btn = gtk::Button::from_icon_name("window-close-symbolic");
        for w in [
            search_entry.clone().upcast::<gtk::Widget>(),
            search_count.clone().upcast(),
            search_case.clone().upcast(),
            search_regex.clone().upcast(),
            prev_btn.clone().upcast(),
            next_btn.clone().upcast(),
            close_search_btn.clone().upcast(),
        ] {
            search_box.append(&w);
        }
        search_revealer.set_child(Some(&search_box));

        // Terminal Inspector side panel
        let inspector_revealer = gtk::Revealer::new();
        inspector_revealer.set_transition_type(gtk::RevealerTransitionType::SlideLeft);
        let inspector_scroll = gtk::ScrolledWindow::new();
        inspector_scroll.set_min_content_width(290);
        let inspector_body = gtk::Box::new(gtk::Orientation::Vertical, 10);
        inspector_body.add_css_class("ringo-term-inspector");
        inspector_scroll.set_child(Some(&inspector_body));
        inspector_revealer.set_child(Some(&inspector_scroll));

        let start_cwd = initial_cwd
            .clone()
            .or_else(|| cfg.working_directory.as_ref().map(PathBuf::from))
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
            .filter(|p| p.is_dir())
            .unwrap_or_else(|| PathBuf::from("/"));

        let sidebar_cbs = SidebarCallbacks {
            on_cd: {
                let slot = Rc::clone(&win_slot);
                Rc::new(move |path| {
                    let Some(w) = slot.borrow().as_ref().and_then(Weak::upgrade) else {
                        return;
                    };
                    if let Some(s) = w.active_session() {
                        s.send_cd(&path);
                        s.widget.grab_focus();
                    }
                    let w_poll = Rc::downgrade(&w);
                    glib::timeout_add_local_once(Duration::from_millis(120), move || {
                        if let Some(w) = w_poll.upgrade() {
                            w.poll_active_cwd();
                        }
                    });
                })
            },
            on_insert_path: {
                let slot = Rc::clone(&win_slot);
                Rc::new(move |path| {
                    if let Some(w) = slot.borrow().as_ref().and_then(Weak::upgrade) {
                        if let Some(s) = w.active_session() {
                            s.insert_paths(&[path]);
                        }
                    }
                })
            },
            on_open_new_tab: {
                let slot = Rc::clone(&win_slot);
                Rc::new(move |path| {
                    if let Some(w) = slot.borrow().as_ref().and_then(Weak::upgrade) {
                        w.add_tab(Some(path), None);
                    }
                })
            },
            on_copy_path: {
                let slot = Rc::clone(&win_slot);
                Rc::new(move |path| {
                    if let Some(w) = slot.borrow().as_ref().and_then(Weak::upgrade) {
                        w.window.clipboard().set_text(&path.to_string_lossy());
                        if let Some(s) = w.active_session() {
                            s.widget.grab_focus();
                        }
                    }
                })
            },
            on_open_in_files: Rc::new(move |path| {
                let _ = std::process::Command::new("xdg-open").arg(path).spawn();
            }),
            on_refocus_terminal: {
                let slot = Rc::clone(&win_slot);
                Rc::new(move || {
                    if let Some(w) = slot.borrow().as_ref().and_then(Weak::upgrade) {
                        if let Some(s) = w.active_session() {
                            s.widget.grab_focus();
                        }
                    }
                })
            },
            on_prefs_changed: {
                let slot = Rc::clone(&win_slot);
                Rc::new(move |_, _| {
                    if let Some(w) = slot.borrow().as_ref().and_then(Weak::upgrade) {
                        w.save_ui_state(false);
                    }
                })
            },
        };

        let init_pal = theme.effective_palette();
        let sidebar = DirectorySidebar::new(
            &start_cwd,
            sidebar_prefs.show_siblings,
            sidebar_prefs.show_hidden,
            sidebar_prefs.visible,
            init_pal.accent_bg,
            theme.dark.get(),
            sidebar_cbs,
        );
        sidebar.widget().set_visible(sidebar_prefs.visible);

        let overlay = gtk::Overlay::new();
        overlay.set_child(Some(&tab_view));
        overlay.add_overlay(&search_revealer);

        let sidebar_paned = gtk::Paned::new(gtk::Orientation::Horizontal);
        sidebar_paned.set_hexpand(true);
        sidebar_paned.set_vexpand(true);
        sidebar_paned.set_wide_handle(false);
        sidebar_paned.set_start_child(Some(sidebar.widget()));
        sidebar_paned.set_end_child(Some(&overlay));
        sidebar_paned.set_resize_start_child(false);
        sidebar_paned.set_shrink_start_child(false);
        sidebar_paned.set_resize_end_child(true);
        sidebar_paned.set_shrink_end_child(false);
        sidebar_paned.set_position(sidebar_prefs.width);

        let content_row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        content_row.set_hexpand(true);
        content_row.set_vexpand(true);
        content_row.append(&sidebar_paned);
        content_row.append(&inspector_revealer);

        let toolbar_view = adw::ToolbarView::new();
        if cfg.gtk_titlebar && cfg.titlebar_style != TitlebarStyle::Hidden {
            toolbar_view.add_top_bar(&header);
            toolbar_view.add_top_bar(tab_bar.widget());
        }
        toolbar_view.set_content(Some(&content_row));
        tab_overview.set_child(Some(&toolbar_view));
        window.set_content(Some(&tab_overview));

        let win = Rc::new(Self {
            window: window.clone(),
            app: app.clone(),
            theme: Rc::clone(&theme),
            tab_view: tab_view.clone(),
            tab_bar,
            tab_overview: tab_overview.clone(),
            title_widget,
            search_revealer: search_revealer.clone(),
            search_entry: search_entry.clone(),
            search_count: search_count.clone(),
            search_case: search_case.clone(),
            search_regex: search_regex.clone(),
            inspector_revealer: inspector_revealer.clone(),
            inspector_body,
            sidebar,
            sidebar_paned: sidebar_paned.clone(),
            sidebar_toggle_btn: sidebar_toggle_btn.clone(),
            sidebar_visible: Cell::new(sidebar_prefs.visible),
            sidebar_width: Cell::new(sidebar_prefs.width),
            sidebar_btn_guard: Cell::new(false),
            persist_state,
            sidebar_cli_overridden: cfg.cli_sidebar_override.is_some(),
            sidebar_toggled_by_user: Cell::new(false),
            state_save_timer: RefCell::new(None),
            last_observed_cwd: RefCell::new(Some(start_cwd)),
            tabs: RefCell::new(Vec::new()),
        });
        *win_slot.borrow_mut() = Some(Rc::downgrade(&win));

        // Wire sidebar toggle and resize tracking
        {
            let w = Rc::downgrade(&win);
            sidebar_toggle_btn.connect_toggled(move |b| {
                if let Some(w) = w.upgrade() {
                    if !w.sidebar_btn_guard.get() {
                        w.set_sidebar_visible(b.is_active());
                    }
                }
            });
        }
        {
            let w = Rc::downgrade(&win);
            sidebar_paned.connect_position_notify(move |p| {
                if let Some(w) = w.upgrade() {
                    if w.sidebar_visible.get() && w.sidebar.widget().is_mapped() {
                        let clamped = p.position().clamp(MIN_SIDEBAR_WIDTH, MAX_SIDEBAR_WIDTH);
                        if clamped != w.sidebar_width.get() {
                            w.sidebar_width.set(clamped);
                            w.schedule_save_ui_state();
                        }
                    }
                }
            });
        }

        // Wire buttons
        {
            let w = Rc::downgrade(&win);
            new_tab_btn.connect_clicked(move |_| {
                if let Some(w) = w.upgrade() { w.perform_action(&Action::NewTab); }
            });
        }
        {
            let w = Rc::downgrade(&win);
            split_right_btn.connect_clicked(move |_| {
                if let Some(w) = w.upgrade() { w.perform_action(&Action::NewSplit(SplitDir::Right)); }
            });
        }
        {
            let w = Rc::downgrade(&win);
            split_down_btn.connect_clicked(move |_| {
                if let Some(w) = w.upgrade() { w.perform_action(&Action::NewSplit(SplitDir::Down)); }
            });
        }
        {
            let w = Rc::downgrade(&win);
            search_btn.connect_clicked(move |_| {
                if let Some(w) = w.upgrade() { w.perform_action(&Action::StartSearch); }
            });
        }
        {
            let w = Rc::downgrade(&win);
            palette_btn.connect_clicked(move |_| {
                if let Some(w) = w.upgrade() { w.perform_action(&Action::ToggleCommandPalette); }
            });
        }
        {
            let w = Rc::downgrade(&win);
            tab_overview.connect_create_tab(move |_| {
                let w = w.upgrade().expect("window alive");
                w.add_tab(w.active_cwd(), None)
            });
        }

        // Wire search signals
        {
            let w = Rc::downgrade(&win);
            search_entry.connect_search_changed(move |_| {
                if let Some(w) = w.upgrade() { w.run_search(); }
            });
            let w2 = Rc::downgrade(&win);
            search_entry.connect_activate(move |_| {
                if let Some(w) = w2.upgrade() { w.nav_search(1); }
            });
            let w3 = Rc::downgrade(&win);
            search_case.connect_toggled(move |_| {
                if let Some(w) = w3.upgrade() { w.run_search(); }
            });
            let w4 = Rc::downgrade(&win);
            search_regex.connect_toggled(move |_| {
                if let Some(w) = w4.upgrade() { w.run_search(); }
            });
            let w5 = Rc::downgrade(&win);
            prev_btn.connect_clicked(move |_| {
                if let Some(w) = w5.upgrade() { w.nav_search(-1); }
            });
            let w6 = Rc::downgrade(&win);
            next_btn.connect_clicked(move |_| {
                if let Some(w) = w6.upgrade() { w.nav_search(1); }
            });
            let w7 = Rc::downgrade(&win);
            close_search_btn.connect_clicked(move |_| {
                if let Some(w) = w7.upgrade() { w.perform_action(&Action::EndSearch); }
            });
        }

        // Tab switch updates title & focus
        {
            let w = Rc::downgrade(&win);
            tab_view.connect_selected_page_notify(move |_| {
                if let Some(w) = w.upgrade() {
                    w.refresh_title();
                    w.sync_sidebar_cwd(false);
                    if let Some(tab) = w.active_tab() {
                        tab.active_session.borrow().widget.grab_focus();
                    }
                    if w.inspector_revealer.reveals_child() {
                        w.refresh_inspector();
                    }
                }
            });
        }
        {
            let w = Rc::downgrade(&win);
            tab_view.connect_close_page(move |_, page| {
                if let Some(w) = w.upgrade() {
                    let removed = {
                        let mut tabs = w.tabs.borrow_mut();
                        tabs.iter()
                            .position(|t| t.page == *page)
                            .map(|idx| tabs.remove(idx))
                    };
                    if let Some(tab) = removed {
                        terminate_tab_sessions(&tab);
                    }
                    if w.tabs.borrow().is_empty() {
                        w.save_ui_state(false);
                        w.window.close();
                    } else if let Some(tab) = w.active_tab() {
                        tab.active_session.borrow().widget.grab_focus();
                    }
                }
                glib::Propagation::Proceed
            });
        }
        {
            let w = Rc::downgrade(&win);
            window.connect_close_request(move |_| {
                if let Some(w) = w.upgrade() {
                    w.save_ui_state(false);
                    let drained: Vec<Rc<TabEntry>> = w.tabs.borrow_mut().drain(..).collect();
                    for tab in drained {
                        terminate_tab_sessions(&tab);
                    }
                }
                glib::Propagation::Proceed
            });
        }

        // Subscribe to live Ringo accent/config/glass-tint updates
        {
            let w = Rc::downgrade(&win);
            theme.on_change(move |pal, cfg, tint| {
                if let Some(w) = w.upgrade() {
                    w.apply_live_theme(pal, cfg, tint);
                }
            });
        }

        win.add_tab(initial_cwd, initial_cmd);

        // Periodic CWD poller for non-OSC7 shells / subshells
        {
            let w_poll = Rc::downgrade(&win);
            glib::timeout_add_local(Duration::from_millis(350), move || {
                let Some(w) = w_poll.upgrade() else {
                    return glib::ControlFlow::Break;
                };
                w.poll_active_cwd();
                glib::ControlFlow::Continue
            });
        }

        win
    }

    fn cancel_state_save_timer(&self) {
        if let Some(src) = self.state_save_timer.borrow_mut().take() {
            src.remove();
        }
    }

    fn save_ui_state(&self, force_visible: bool) {
        self.cancel_state_save_timer();
        if !self.persist_state {
            return;
        }
        let mut state = UiState::load_default();
        if force_visible || !self.sidebar_cli_overridden || self.sidebar_toggled_by_user.get() {
            state.sidebar_visible = Some(self.sidebar_visible.get());
        }
        state.sidebar_width = Some(
            self.sidebar_width
                .get()
                .clamp(MIN_SIDEBAR_WIDTH, MAX_SIDEBAR_WIDTH),
        );
        state.sidebar_show_siblings = Some(self.sidebar.show_siblings());
        state.sidebar_show_hidden = Some(self.sidebar.show_hidden());
        let _ = state.save_default();
    }

    fn schedule_save_ui_state(self: &Rc<Self>) {
        if !self.persist_state {
            return;
        }
        self.cancel_state_save_timer();
        let weak = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(Duration::from_millis(250), move || {
            if let Some(w) = weak.upgrade() {
                *w.state_save_timer.borrow_mut() = None;
                w.save_ui_state(false);
            }
        });
        *self.state_save_timer.borrow_mut() = Some(id);
    }

    fn set_sidebar_visible(&self, show: bool) {
        self.sidebar_toggled_by_user.set(true);
        self.sidebar_visible.set(show);
        self.sidebar.widget().set_visible(show);
        if self.sidebar_toggle_btn.is_active() != show {
            self.sidebar_btn_guard.set(true);
            self.sidebar_toggle_btn.set_active(show);
            self.sidebar_btn_guard.set(false);
        }
        if show {
            self.sidebar_paned.set_position(self.sidebar_width.get());
            if let Some(dir) = self
                .active_session()
                .and_then(|s| s.state.borrow().current_cwd())
            {
                *self.last_observed_cwd.borrow_mut() = Some(dir.clone());
                self.sidebar.set_cwd(&dir);
            }
            self.sidebar.refresh(true);
        }
        self.save_ui_state(true);
        if let Some(s) = self.active_session() {
            s.widget.grab_focus();
        }
    }

    fn poll_active_cwd(&self) {
        let Some(dir) = self.active_session().and_then(|s| s.state.borrow().current_cwd()) else {
            return;
        };
        let changed = self
            .last_observed_cwd
            .borrow()
            .as_ref()
            .map(|prev| prev != &dir)
            .unwrap_or(true);
        if changed {
            *self.last_observed_cwd.borrow_mut() = Some(dir.clone());
            self.refresh_title();
            if self.sidebar_visible.get() {
                self.sidebar.set_cwd(&dir);
            }
        }
    }

    fn sync_sidebar_cwd(&self, refresh_existing: bool) {
        if !self.sidebar_visible.get() {
            return;
        }
        let Some(dir) = self.active_session().and_then(|s| s.state.borrow().current_cwd()) else {
            return;
        };
        let changed = self
            .last_observed_cwd
            .borrow()
            .as_ref()
            .map(|prev| prev != &dir)
            .unwrap_or(true);
        if changed {
            *self.last_observed_cwd.borrow_mut() = Some(dir.clone());
            self.sidebar.set_cwd(&dir);
        } else if refresh_existing {
            self.sidebar.refresh(false);
        }
    }

    fn apply_live_theme(&self, pal: &TerminalPalette, cfg: &Config, tint: f64) {
        for tab in self.tabs.borrow().iter() {
            let mut sessions = Vec::new();
            tab.root_split.borrow().collect_sessions(&mut sessions);
            for s in sessions {
                let needs_font_recompute = {
                    let mut st = s.state.borrow_mut();
                    let layout_changed = st.config.font_families != cfg.font_families
                        || (st.config.font_size - cfg.font_size).abs() > 1e-6
                        || st.config.font_thicken != cfg.font_thicken
                        || st.config.adjust_cell_height != cfg.adjust_cell_height
                        || st.config.adjust_cell_width != cfg.adjust_cell_width
                        || st.config.window_padding_x != cfg.window_padding_x
                        || st.config.window_padding_y != cfg.window_padding_y;
                    st.apply_palette(pal);
                    st.apply_config(cfg);
                    st.glass_tint = tint;
                    layout_changed
                };
                if needs_font_recompute {
                    s.recompute_font();
                } else {
                    s.widget.queue_draw();
                }
            }
        }
        self.tab_bar
            .set_autohide(cfg.titlebar_style != TitlebarStyle::Tabs);
        self.sidebar
            .set_theme_colors(pal.accent_bg, self.theme.dark.get());
        if self.inspector_revealer.reveals_child() {
            self.refresh_inspector();
        }
        self.refresh_title();
    }

    fn active_tab(&self) -> Option<Rc<TabEntry>> {
        let sel = self.tab_view.selected_page()?;
        self.tabs.borrow().iter().find(|t| t.page == sel).cloned()
    }

    fn active_session(&self) -> Option<Rc<TerminalSession>> {
        self.active_tab().map(|t| Rc::clone(&t.active_session.borrow()))
    }

    fn active_cwd(&self) -> Option<PathBuf> {
        let inherit = self.theme.config.borrow().window_inherit_working_directory;
        if !inherit {
            return None;
        }
        self.active_session()?.state.borrow().current_cwd()
    }

    fn refresh_title(&self) {
        let Some(s) = self.active_session() else {
            return;
        };
        let st = s.state.borrow();
        let title = if st.terminal.title.is_empty() {
            "ターミナル".to_string()
        } else {
            st.terminal.title.clone()
        };
        self.title_widget.set_title(&title);
        let cwd_opt = st.current_cwd();
        if st.config.window_subtitle == SubtitleMode::WorkingDirectory {
            let cwd_str = cwd_opt
                .as_ref()
                .map(|p| shorten_home(&p.to_string_lossy()))
                .unwrap_or_default();
            self.title_widget.set_subtitle(&cwd_str);
        } else {
            self.title_widget.set_subtitle("");
        }
        if let Some(tab) = self.active_tab() {
            let tab_label = if let Some(ref cwd) = cwd_opt {
                cwd.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| title.clone())
            } else {
                title.clone()
            };
            let tooltip_str = cwd_opt
                .as_ref()
                .map(|p| shorten_home(&p.to_string_lossy()))
                .unwrap_or(title);
            tab.page.set_title(&tab_label);
            tab.page.set_tooltip(&tooltip_str);
        }
        drop(st);
        self.tab_bar.sync_state();
    }

    fn make_session(
        self: &Rc<Self>,
        tab_ref: &Rc<RefCell<Weak<TabEntry>>>,
        cwd: Option<PathBuf>,
        cmd: Option<Vec<String>>,
    ) -> Rc<TerminalSession> {
        let cfg = self.theme.config.borrow().clone();
        let pal = self.theme.effective_palette();
        let tint = self.theme.glass_tint.get();

        let w_act = Rc::downgrade(self);
        let on_action: Rc<dyn Fn(&Action)> = Rc::new(move |act| {
            if let Some(w) = w_act.upgrade() {
                w.perform_action(act);
            }
        });

        let tab_focus = Rc::clone(tab_ref);
        let w_focus = Rc::downgrade(self);
        let holder: Rc<RefCell<Weak<TerminalSession>>> = Rc::new(RefCell::new(Weak::new()));
        let holder_focus = Rc::clone(&holder);
        let on_focus: Rc<dyn Fn()> = Rc::new(move || {
            if let (Some(tab), Some(s)) = (
                tab_focus.borrow().upgrade(),
                holder_focus.borrow().upgrade(),
            ) {
                *tab.active_session.borrow_mut() = s;
            }
            if let Some(w) = w_focus.upgrade() {
                w.refresh_title();
                w.sync_sidebar_cwd(false);
                if w.inspector_revealer.reveals_child() {
                    w.refresh_inspector();
                }
            }
        });

        let w_title = Rc::downgrade(self);
        let on_title = Box::new(move |_t: &str| {
            if let Some(w) = w_title.upgrade() {
                w.refresh_title();
            }
        });

        let w_cwd = Rc::downgrade(self);
        let on_cwd = Box::new(move |_c: &str| {
            if let Some(w) = w_cwd.upgrade() {
                w.refresh_title();
                w.sync_sidebar_cwd(false);
            }
        });

        let w_prompt = Rc::downgrade(self);
        let on_prompt_mark: Box<dyn Fn(PromptMarkKind, Option<i32>)> =
            Box::new(move |kind, _exit_code| {
                if matches!(kind, PromptMarkKind::CommandEnd) {
                    if let Some(w) = w_prompt.upgrade() {
                        w.sync_sidebar_cwd(true);
                    }
                }
            });

        let w_exit = Rc::downgrade(self);
        let holder_exit = Rc::clone(&holder);
        let on_exit = Box::new(move |_code: Option<i32>| {
            if let (Some(w), Some(s)) = (w_exit.upgrade(), holder_exit.borrow().upgrade()) {
                w.close_session(&s, false);
            }
        });

        let opts = TerminalSessionOptions {
            extra_env: Vec::new(),
            on_prompt_mark: Some(on_prompt_mark),
            show_split_menu_items: true,
        };
        let session = TerminalSession::new_with_options(
            cfg, pal, tint, cwd, cmd, opts, on_action, on_focus, on_title, on_cwd, on_exit,
        );
        *holder.borrow_mut() = Rc::downgrade(&session);
        session
    }

    pub fn add_tab(self: &Rc<Self>, cwd: Option<PathBuf>, cmd: Option<Vec<String>>) -> adw::TabPage {
        let container = gtk::Box::new(gtk::Orientation::Vertical, 0);
        container.set_hexpand(true);
        container.set_vexpand(true);

        let tab_slot: Rc<RefCell<Weak<TabEntry>>> = Rc::new(RefCell::new(Weak::new()));
        let session = self.make_session(&tab_slot, cwd, cmd);
        container.append(&session.widget);

        let page = self.tab_view.append(&container);
        page.set_title("ターミナル");

        let entry = Rc::new(TabEntry {
            page: page.clone(),
            container,
            root_split: RefCell::new(SplitNode::Leaf(Rc::clone(&session))),
            active_session: RefCell::new(Rc::clone(&session)),
            zoomed: Cell::new(false),
        });
        *tab_slot.borrow_mut() = Rc::downgrade(&entry);
        self.tabs.borrow_mut().push(entry);
        self.tab_view.set_selected_page(&page);
        session.widget.grab_focus();
        self.refresh_title();
        self.sync_sidebar_cwd(false);
        page
    }

    fn close_session(&self, target: &Rc<TerminalSession>, terminate_pty: bool) {
        if terminate_pty {
            terminate_session_safe(target);
        }
        let mut drop_page = None;
        for tab in self.tabs.borrow().iter() {
            let removed = tab.root_split.borrow_mut().remove_leaf(target);
            match removed {
                Some(false) => {
                    drop_page = Some(tab.page.clone());
                    break;
                }
                Some(true) => {
                    tab.root_split.borrow().set_zoom(None);
                    tab.zoomed.set(false);
                    crate::split::sync_container(&tab.container, &tab.root_split.borrow().widget());
                    let mut rem = Vec::new();
                    tab.root_split.borrow().collect_sessions(&mut rem);
                    if let Some(first) = rem.first() {
                        *tab.active_session.borrow_mut() = Rc::clone(first);
                        first.widget.grab_focus();
                    }
                    self.refresh_title();
                    self.sync_sidebar_cwd(false);
                    return;
                }
                None => {}
            }
        }
        if let Some(page) = drop_page {
            self.tab_view.close_page(&page);
        }
    }

    fn run_search(&self) {
        let Some(s) = self.active_session() else { return };
        let q = self.search_entry.text().to_string();
        if q.is_empty() {
            s.clear_search();
            self.search_count.set_label("0/0");
            return;
        }
        let (idx, total) = s.update_search(&q, self.search_case.is_active(), self.search_regex.is_active());
        self.search_count.set_label(&format!("{idx}/{total}"));
    }

    fn nav_search(&self, delta: i32) {
        let Some(s) = self.active_session() else { return };
        let (idx, total) = s.navigate_search(delta);
        self.search_count.set_label(&format!("{idx}/{total}"));
    }

    fn refresh_inspector(&self) {
        while let Some(child) = self.inspector_body.first_child() {
            self.inspector_body.remove(&child);
        }
        let header = gtk::Label::new(Some("Terminal Inspector"));
        header.add_css_class("heading");
        header.set_xalign(0.0);
        self.inspector_body.append(&header);

        let pal = self.theme.effective_palette();
        let bundle = self.theme.bundle.borrow();
        let accent_lbl = gtk::Label::new(Some(&format!("パレット: {} ({})", bundle.label, bundle.mode)));
        accent_lbl.add_css_class("caption");
        accent_lbl.set_xalign(0.0);
        self.inspector_body.append(&accent_lbl);

        // Live Ringo accent palette swatches
        let grid = gtk::Grid::new();
        grid.set_column_spacing(4);
        grid.set_row_spacing(4);
        for (idx, c) in pal.palette.iter().enumerate() {
            let sw = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            sw.add_css_class("ringo-term-swatch");
            sw.set_tooltip_text(Some(&format!("ANSI {idx}: {}", c.hex())));
            let prov = gtk::CssProvider::new();
            prov.load_from_string(&format!("box {{ background-color: {}; }}", c.hex()));
            sw.style_context().add_provider(&prov, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
            grid.attach(&sw, (idx % 8) as i32, (idx / 8) as i32, 1, 1);
        }
        self.inspector_body.append(&grid);

        if let Some(s) = self.active_session() {
            let st = s.state.borrow();
            let pid = st.pty.as_ref().map(|p| p.child_pid().to_string()).unwrap_or_else(|| "-".into());
            let cwd = st.current_cwd().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|| "-".into());
            let info = format!(
                "PID: {pid}\nCWD: {cwd}\nSize: {} cols × {} rows\nScrollback: {} lines\nBG/FG: {} / {}\nAccent/Cursor: {} / {}\nOpacity: {:.2} (glass-tint: {:.2})",
                st.terminal.cols(),
                st.terminal.rows(),
                st.terminal.grid().scrollback.len(),
                pal.background.hex(),
                pal.foreground.hex(),
                pal.accent_bg.hex(),
                pal.cursor_color.hex(),
                st.effective_bg_opacity(),
                st.glass_tint,
            );
            let lbl = gtk::Label::new(Some(&info));
            lbl.set_xalign(0.0);
            lbl.set_wrap(true);
            lbl.set_selectable(true);
            lbl.add_css_class("caption");
            self.inspector_body.append(&lbl);

            let modes = st.terminal.modes.summary_lines();
            let mode_lbl = gtk::Label::new(Some(&format!("Modes: {}", if modes.is_empty() { "default".into() } else { modes.join(", ") })));
            mode_lbl.set_xalign(0.0);
            mode_lbl.set_wrap(true);
            mode_lbl.add_css_class("caption");
            self.inspector_body.append(&mode_lbl);

            let trace_hdr = gtk::Label::new(Some("Recent VT Sequences"));
            trace_hdr.add_css_class("heading");
            trace_hdr.set_xalign(0.0);
            self.inspector_body.append(&trace_hdr);
            let trace_txt = st.terminal.recent_sequences.iter().rev().take(16).cloned().collect::<Vec<_>>().join("\n");
            let trace_lbl = gtk::Label::new(Some(&trace_txt));
            trace_lbl.set_xalign(0.0);
            trace_lbl.add_css_class("monospace");
            trace_lbl.add_css_class("caption");
            self.inspector_body.append(&trace_lbl);
        }
    }

    fn show_command_palette(self: &Rc<Self>) {
        let dialog = adw::Dialog::builder()
            .title("コマンドパレット")
            .content_width(440)
            .content_height(380)
            .build();
        let tv = adw::ToolbarView::new();
        tv.add_top_bar(&adw::HeaderBar::new());

        let root = gtk::Box::new(gtk::Orientation::Vertical, 8);
        root.set_margin_top(10);
        root.set_margin_bottom(12);
        root.set_margin_start(12);
        root.set_margin_end(12);

        let entry = gtk::SearchEntry::new();
        entry.set_placeholder_text(Some("アクションを検索..."));
        root.append(&entry);

        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::Single);
        let scroll = gtk::ScrolledWindow::new();
        scroll.set_vexpand(true);
        scroll.set_child(Some(&list));
        root.append(&scroll);

        let entries: Vec<(&str, &str, Action)> = vec![
            ("新しいタブ", "Ctrl+Shift+T", Action::NewTab),
            ("タブを閉じる", "Ctrl+Shift+W", Action::CloseTab),
            ("新しいウィンドウ", "Ctrl+Shift+N", Action::NewWindow),
            ("左右に分割", "Ctrl+Shift+O", Action::NewSplit(SplitDir::Right)),
            ("上下に分割", "Ctrl+Shift+E", Action::NewSplit(SplitDir::Down)),
            ("現在のペインを閉じる", "Ctrl+Shift+W", Action::CloseSurface),
            ("分割ズーム切替", "Ctrl+Shift+Enter", Action::ToggleSplitZoom),
            ("分割サイズを均等化", "", Action::EqualizeSplits),
            ("検索", "Ctrl+Shift+F", Action::StartSearch),
            ("タブ一覧", "", Action::ToggleTabOverview),
            ("フォント拡大", "Ctrl++", Action::IncreaseFontSize(1)),
            ("フォント縮小", "Ctrl+-", Action::DecreaseFontSize(1)),
            ("フォントサイズをリセット", "Ctrl+0", Action::ResetFontSize),
            ("全画面切替", "Ctrl+Enter", Action::ToggleFullscreen),
            ("透過切替", "", Action::ToggleBackgroundOpacity),
            ("ディレクトリツリー（サイドバー）", "Ctrl+Shift+B", Action::ToggleSidebar),
            ("ターミナルインスペクター", "Ctrl+Shift+I", Action::ToggleInspector),
            ("設定ファイルを開く", "Ctrl+,", Action::OpenConfig),
            ("設定・アクセントを再読込", "Ctrl+Shift+,", Action::ReloadConfig),
            ("画面をクリア", "", Action::ClearScreen),
            ("すべて選択", "Ctrl+Shift+A", Action::SelectAll),
            ("コピー", "Ctrl+Shift+C", Action::CopyToClipboard),
            ("貼り付け", "Ctrl+Shift+V", Action::PasteFromClipboard),
        ];

        let rebuild = {
            let list = list.clone();
            let entries = entries.clone();
            move |filter: &str| {
                while let Some(c) = list.first_child() {
                    list.remove(&c);
                }
                let q = filter.to_ascii_lowercase();
                for (idx, (label, hint, _)) in entries.iter().enumerate() {
                    if !q.is_empty() && !label.to_ascii_lowercase().contains(&q) && !hint.to_ascii_lowercase().contains(&q) {
                        continue;
                    }
                    let row = gtk::ListBoxRow::new();
                    row.add_css_class("ringo-term-palette-row");
                    row.set_widget_name(&idx.to_string());
                    let hb = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                    let lbl = gtk::Label::new(Some(label));
                    lbl.set_hexpand(true);
                    lbl.set_xalign(0.0);
                    let hlbl = gtk::Label::new(Some(hint));
                    hlbl.add_css_class("caption");
                    hlbl.add_css_class("dimmed");
                    hb.append(&lbl);
                    hb.append(&hlbl);
                    row.set_child(Some(&hb));
                    list.append(&row);
                }
            }
        };
        rebuild("");

        let rebuild_cb = rebuild.clone();
        entry.connect_search_changed(move |e| rebuild_cb(&e.text()));

        let w_weak = Rc::downgrade(self);
        let dlg = dialog.clone();
        let entries_act = entries.clone();
        list.connect_row_activated(move |_, row| {
            if let Ok(idx) = row.widget_name().parse::<usize>() {
                if let Some((_, _, act)) = entries_act.get(idx) {
                    dlg.close();
                    if let Some(w) = w_weak.upgrade() {
                        w.perform_action(act);
                    }
                }
            }
        });

        tv.set_content(Some(&root));
        dialog.set_child(Some(&tv));
        dialog.present(Some(&self.window));
        entry.grab_focus();
    }

    pub fn perform_action(self: &Rc<Self>, action: &Action) {
        match action {
            Action::CopyToClipboard => if let Some(s) = self.active_session() { s.copy_selection(); },
            Action::PasteFromClipboard => if let Some(s) = self.active_session() { s.paste_clipboard(); },
            Action::PasteFromSelection => if let Some(s) = self.active_session() { s.paste_clipboard(); },
            Action::SelectAll => if let Some(s) = self.active_session() { s.select_all(); },
            Action::ClearScreen => if let Some(s) = self.active_session() {
                let mut st = s.state.borrow_mut();
                st.terminal.feed(b"\x1b[2J\x1b[H");
                st.terminal.grid_mut().clear_scrollback();
                s.widget.queue_draw();
            },
            Action::Reset => if let Some(s) = self.active_session() {
                s.state.borrow_mut().terminal.hard_reset();
                s.widget.queue_draw();
            },
            Action::IncreaseFontSize(n) => if let Some(s) = self.active_session() { s.adjust_font_size(*n as f64); },
            Action::DecreaseFontSize(n) => if let Some(s) = self.active_session() { s.adjust_font_size(-(*n as f64)); },
            Action::ResetFontSize => if let Some(s) = self.active_session() { s.reset_font_size(); },
            Action::NewWindow => {
                let w = TerminalWindow::new(
                    &self.app,
                    Rc::clone(&self.theme),
                    self.active_cwd(),
                    None,
                    self.persist_state,
                );
                w.window.present();
                std::mem::forget(w);
            }
            Action::NewTab => { self.add_tab(self.active_cwd(), None); },
            Action::CloseSurface => if let Some(s) = self.active_session() { self.close_session(&s, true); },
            Action::CloseTab => if let Some(p) = self.tab_view.selected_page() { self.tab_view.close_page(&p); },
            Action::CloseWindow => self.window.close(),
            Action::Quit => self.app.quit(),
            Action::PreviousTab => { let _ = self.tab_view.select_previous_page(); },
            Action::NextTab => { let _ = self.tab_view.select_next_page(); },
            Action::LastTab => {
                let n = self.tab_view.n_pages();
                if n > 0 {
                    let p = self.tab_view.nth_page(n - 1);
                    self.tab_view.set_selected_page(&p);
                }
            }
            Action::GotoTab(i) => {
                let n = self.tab_view.n_pages();
                if *i >= 1 && (*i as i32) <= n {
                    let p = self.tab_view.nth_page((*i - 1) as i32);
                    self.tab_view.set_selected_page(&p);
                }
            }
            Action::MoveTab(delta) => {
                if let Some(p) = self.tab_view.selected_page() {
                    let pos = self.tab_view.page_position(&p);
                    let target = (pos + delta).clamp(0, self.tab_view.n_pages() - 1);
                    let _ = self.tab_view.reorder_page(&p, target);
                }
            }
            Action::ToggleTabOverview => self.tab_overview.set_open(!self.tab_overview.is_open()),
            Action::NewSplit(dir) => {
                let Some(tab) = self.active_tab() else { return };
                if tab.zoomed.get() {
                    tab.root_split.borrow().set_zoom(None);
                    tab.zoomed.set(false);
                }
                let target = Rc::clone(&tab.active_session.borrow());
                let cwd = self.active_cwd();
                let tab_slot = Rc::new(RefCell::new(Rc::downgrade(&tab)));
                let new_s = self.make_session(&tab_slot, cwd, None);
                if tab.root_split.borrow_mut().split_leaf(&target, *dir, Rc::clone(&new_s)) {
                    crate::split::sync_container(&tab.container, &tab.root_split.borrow().widget());
                    *tab.active_session.borrow_mut() = Rc::clone(&new_s);
                    new_s.widget.grab_focus();
                    self.refresh_title();
                    self.sync_sidebar_cwd(false);
                }
            }
            Action::GotoSplit(focus) => {
                let Some(tab) = self.active_tab() else { return };
                let active = Rc::clone(&tab.active_session.borrow());
                let next = tab.root_split.borrow().navigate(&active, *focus);
                if let Some(next) = next {
                    *tab.active_session.borrow_mut() = Rc::clone(&next);
                    next.widget.grab_focus();
                }
            }
            Action::ResizeSplit(dir, amt) => {
                let Some(tab) = self.active_tab() else { return };
                let active = Rc::clone(&tab.active_session.borrow());
                tab.root_split.borrow().resize_active(&active, *dir, *amt);
            }
            Action::EqualizeSplits => {
                if let Some(tab) = self.active_tab() {
                    tab.root_split.borrow().equalize();
                }
            }
            Action::ToggleSplitZoom => {
                let Some(tab) = self.active_tab() else { return };
                if !tab.root_split.borrow().is_split() {
                    return;
                }
                if tab.zoomed.get() {
                    tab.root_split.borrow().set_zoom(None);
                    tab.zoomed.set(false);
                } else {
                    let active = Rc::clone(&tab.active_session.borrow());
                    tab.root_split.borrow().set_zoom(Some(&active));
                    tab.zoomed.set(true);
                }
                tab.active_session.borrow().widget.grab_focus();
            }
            Action::StartSearch => {
                self.search_revealer.set_reveal_child(true);
                self.search_entry.grab_focus();
            }
            Action::EndSearch => {
                self.search_revealer.set_reveal_child(false);
                if let Some(s) = self.active_session() {
                    s.clear_search();
                    s.widget.grab_focus();
                }
            }
            Action::NavigateSearch(d) => self.nav_search(*d),
            Action::ScrollToTop => if let Some(s) = self.active_session() {
                s.state.borrow_mut().terminal.grid_mut().scroll_to_top();
                s.widget.queue_draw();
            },
            Action::ScrollToBottom => if let Some(s) = self.active_session() {
                s.state.borrow_mut().terminal.grid_mut().scroll_to_bottom();
                s.widget.queue_draw();
            },
            Action::ScrollPageUp => if let Some(s) = self.active_session() {
                let mut st = s.state.borrow_mut();
                let r = st.terminal.rows() as isize;
                st.terminal.grid_mut().scroll_view(r.saturating_sub(1).max(1));
                s.widget.queue_draw();
            },
            Action::ScrollPageDown => if let Some(s) = self.active_session() {
                let mut st = s.state.borrow_mut();
                let r = st.terminal.rows() as isize;
                st.terminal.grid_mut().scroll_view(-r.saturating_sub(1).max(1));
                s.widget.queue_draw();
            },
            Action::ScrollPageLines(n) => if let Some(s) = self.active_session() {
                s.state.borrow_mut().terminal.grid_mut().scroll_view(*n as isize);
                s.widget.queue_draw();
            },
            Action::JumpToPrompt(d) => if let Some(s) = self.active_session() {
                s.jump_to_prompt(*d);
            },
            Action::ToggleFullscreen => {
                if self.window.is_fullscreen() { self.window.unfullscreen(); } else { self.window.fullscreen(); }
            }
            Action::ToggleMaximize => {
                if self.window.is_maximized() { self.window.unmaximize(); } else { self.window.maximize(); }
            }
            Action::ToggleCommandPalette => self.show_command_palette(),
            Action::ToggleInspector => {
                let show = !self.inspector_revealer.reveals_child();
                self.inspector_revealer.set_reveal_child(show);
                if show { self.refresh_inspector(); }
            }
            Action::ToggleSidebar => {
                self.set_sidebar_visible(!self.sidebar_visible.get());
            }
            Action::ToggleBackgroundOpacity => if let Some(s) = self.active_session() {
                let mut st = s.state.borrow_mut();
                st.opacity_override = if st.opacity_override.is_some() { None } else { Some(1.0) };
                s.widget.queue_draw();
            },
            Action::OpenConfig => {
                let cfg_path = main_config_path(&default_config_home());
                let editor = std::env::var("EDITOR").unwrap_or_else(|_| "ringo-text-editor".to_string());
                let _ = std::process::Command::new(editor).arg(cfg_path).spawn();
            }
            Action::ReloadConfig => {
                if let Some(disp) = gdk::Display::default() {
                    self.theme.reload_config_and_accent(&disp, &[]);
                }
            }
            Action::Text(t) => if let Some(s) = self.active_session() {
                s.state.borrow().write_pty(t.as_bytes());
            },
            Action::Csi(c) => if let Some(s) = self.active_session() {
                s.state.borrow().write_pty(format!("\x1b[{c}").as_bytes());
            },
            Action::Esc(e) => if let Some(s) = self.active_session() {
                s.state.borrow().write_pty(format!("\x1b{e}").as_bytes());
            },
            Action::Ignore | Action::Unbind => {}
        }
    }
}

fn shorten_home(path: &str) -> String {
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() && path.starts_with(&home) {
            let rest = &path[home.len()..];
            if rest.is_empty() {
                return "~".to_string();
            }
            if rest.starts_with('/') {
                return format!("~{rest}");
            }
        }
    }
    path.to_string()
}

// Keep SplitFocus imported cleanly
#[allow(dead_code)]
fn _use_split_focus(_: SplitFocus) {}
