//! MusicWindow: 骨格 (サイドバー | ナビゲーション | 右パネル) と再生バーの重ね合わせ。

use std::cell::RefCell;
use std::process::Command;
use std::rc::Rc;

use adw::prelude::*;
use gtk::gdk;
use gtk::gio;
use gtk::glib;

use crate::common::{log, APP_ID, APP_NAME};
use crate::context::{AppContext, NavParams};
use crate::fullscreen::FullscreenPlayer;
use crate::pages::{create_page, is_sidebar_page};
use crate::panels::{LyricsPanel, QueuePanel};
use crate::playerbar::{PlayerBar, BAR_HEIGHT, TINY};
use crate::sidebar::{page_key, Sidebar};
use crate::widgets::{empty_state, inside_popover, is_text_input, SidebarGlyph};

const MIN_WIDTH: i32 = 760;
const MIN_HEIGHT: i32 = 520;
const SIDEBAR_WIDTH: i32 = 220;
const PANEL_WIDTH: i32 = 300;
const BAR_MAX_WIDTH: i32 = 780;
const BAR_SIDE_MARGIN: i32 = 28;
const BAR_BOTTOM_MARGIN: i32 = 14;
const FADE_HEIGHT: i32 = 110;
const UNSUPPORTED_BANNER: &str =
    "この cliamp は拡張 IPC に対応していません。再生の操作だけ使えます";

struct WindowInner {
    ctx: AppContext,
    window: adw::ApplicationWindow,
    toasts: adw::ToastOverlay,
    root_stack: gtk::Stack,
    split: adw::OverlaySplitView,
    panel_split: adw::OverlaySplitView,
    nav: adw::NavigationView,
    sidebar: Sidebar,
    player_bar: PlayerBar,
    lyrics_panel: LyricsPanel,
    queue_panel: QueuePanel,
    panel_stack: gtk::Stack,
    banner: adw::Banner,
    offline: adw::ToolbarView,
    offline_socket: gtk::Label,
    fullscreen: Option<FullscreenPlayer>,
    we_fullscreened: bool,
    panel: String,
    current_page_id: String,
    current_params: NavParams,
}

#[derive(Clone)]
pub struct MusicWindow {
    pub window: adw::ApplicationWindow,
    inner: Rc<RefCell<WindowInner>>,
}

impl MusicWindow {
    pub fn new(app: &adw::Application, ctx: AppContext, initial_page: Option<String>) -> Self {
        let win = adw::ApplicationWindow::builder()
            .application(app)
            .title(APP_NAME)
            .icon_name(APP_ID)
            .build();
        win.add_css_class("music");
        win.add_css_class("music-window");
        win.set_size_request(MIN_WIDTH, MIN_HEIGHT);

        {
            let st_rc = ctx.state();
            let st = st_rc.borrow();
            win.set_default_size(
                st.window_width.max(MIN_WIDTH),
                st.window_height.max(MIN_HEIGHT),
            );
            if st.window_maximized {
                win.maximize();
            }
        }

        let toasts = adw::ToastOverlay::new();
        win.set_content(Some(&toasts));

        let root_stack = gtk::Stack::new();
        root_stack.set_transition_type(gtk::StackTransitionType::Crossfade);
        root_stack.set_transition_duration(260);
        toasts.set_child(Some(&root_stack));

        // サイドバー | 内容
        let split = adw::OverlaySplitView::new();
        split.add_css_class("music-split");
        split.set_min_sidebar_width(SIDEBAR_WIDTH as f64);
        split.set_max_sidebar_width(SIDEBAR_WIDTH as f64);
        split.set_sidebar_width_fraction(0.2);
        split.set_enable_show_gesture(true);
        root_stack.add_named(&split, Some("main"));

        // 内容 | 右パネル
        let panel_split = adw::OverlaySplitView::new();
        panel_split.add_css_class("music-panel-split");
        panel_split.set_sidebar_position(gtk::PackType::End);
        panel_split.set_min_sidebar_width(PANEL_WIDTH as f64);
        panel_split.set_max_sidebar_width(PANEL_WIDTH as f64);
        panel_split.set_sidebar_width_fraction(0.3);
        panel_split.set_show_sidebar(false);
        panel_split.set_pin_sidebar(true);
        panel_split.set_enable_show_gesture(false);

        let bar_layer = gtk::Overlay::new();
        bar_layer.add_css_class("music-bar-layer");
        bar_layer.set_child(Some(&panel_split));
        split.set_content(Some(&bar_layer));

        let column = gtk::Box::new(gtk::Orientation::Vertical, 0);
        column.add_css_class("music-content-column");

        let banner = adw::Banner::new(UNSUPPORTED_BANNER);
        banner.set_use_markup(false);
        banner.add_css_class("music-banner");
        banner.set_revealed(false);
        column.append(&banner);

        let content = gtk::Overlay::new();
        content.add_css_class("music-content");
        content.set_vexpand(true);
        content.set_hexpand(true);
        column.append(&content);
        panel_split.set_content(Some(&column));

        let nav = adw::NavigationView::new();
        nav.add_css_class("music-nav");
        content.set_child(Some(&nav));

        let (offline, offline_socket) = build_offline(&ctx);
        offline.set_visible(false);
        content.add_overlay(&offline);

        let fade = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        fade.add_css_class("music-bar-fade");
        fade.set_can_target(false);
        fade.set_valign(gtk::Align::End);
        fade.set_size_request(-1, FADE_HEIGHT);
        content.add_overlay(&fade);

        let player_bar = PlayerBar::new(ctx.clone());
        bar_layer.add_overlay(&player_bar.widget);

        // 再生バーの配置計算 (パネル重なり対応・中央下最大幅 780)
        {
            let ps_c = panel_split.clone();
            let pb_w = player_bar.widget.clone();
            bar_layer.connect_get_child_position(move |layer, widget| {
                if *widget != pb_w {
                    return None;
                }
                let layer_w = layer.width() as f64;
                let layer_h = layer.height();
                if layer_w <= 0.0 || layer_h <= 0 {
                    return None;
                }
                let panel_over = ps_c.shows_sidebar() && ps_c.is_collapsed();
                let panel_side = ps_c.shows_sidebar() && !ps_c.is_collapsed();
                let mut avail = if panel_side {
                    (layer_w - PANEL_WIDTH as f64).max(300.0)
                } else {
                    layer_w
                };
                if panel_over && avail - (PANEL_WIDTH as f64) - (2 * BAR_SIDE_MARGIN) as f64 > TINY as f64 {
                    avail -= PANEL_WIDTH as f64;
                }
                let (min_w, _, _, _) = widget.measure(gtk::Orientation::Horizontal, -1);
                let mut bar_w = (BAR_MAX_WIDTH as f64).min(avail - (2 * BAR_SIDE_MARGIN) as f64);
                if bar_w < min_w as f64 {
                    bar_w = (avail - 16.0).min((min_w as f64).max(bar_w));
                }
                let bar_w = bar_w.max(1.0) as i32;
                let x = ((avail - bar_w as f64) / 2.0).max(0.0) as i32;
                let y = (layer_h - BAR_HEIGHT - BAR_BOTTOM_MARGIN).max(0);
                Some(gdk::Rectangle::new(x, y, bar_w, BAR_HEIGHT))
            });
        }

        let panel_stack = gtk::Stack::new();
        panel_stack.add_css_class("music-panel-stack");
        panel_stack.set_transition_type(gtk::StackTransitionType::Crossfade);
        panel_stack.set_transition_duration(160);
        let lyrics_panel = LyricsPanel::new(ctx.clone());
        let queue_panel = QueuePanel::new(ctx.clone());
        panel_stack.add_named(&lyrics_panel.widget, Some("lyrics"));
        panel_stack.add_named(&queue_panel.widget, Some("queue"));
        panel_split.set_sidebar(Some(&panel_stack));

        // Breakpoints
        let bp_panel = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
            adw::BreakpointConditionLengthType::MaxWidth,
            1080.0,
            adw::LengthUnit::Px,
        ));
        bp_panel.add_setter(&panel_split, "collapsed", Some(&true.to_value()));
        win.add_breakpoint(bp_panel);

        let bp_narrow = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
            adw::BreakpointConditionLengthType::MaxWidth,
            760.0,
            adw::LengthUnit::Px,
        ));
        bp_narrow.add_setter(&panel_split, "collapsed", Some(&true.to_value()));
        bp_narrow.add_setter(&split, "collapsed", Some(&true.to_value()));
        win.add_breakpoint(bp_narrow);

        // Sidebar (後から on_select を接続するために placeholder closure で作って hooks に繋ぐ)
        let nav_cb: Rc<RefCell<Option<Box<dyn Fn(&str, NavParams)>>>> = Rc::new(RefCell::new(None));
        let nav_cb_sb = Rc::clone(&nav_cb);
        let sidebar = Sidebar::new(ctx.clone(), move |pid, params| {
            if let Some(ref f) = *nav_cb_sb.borrow() {
                f(pid, params);
            }
        });
        split.set_sidebar(Some(&sidebar.widget));

        let inner = Rc::new(RefCell::new(WindowInner {
            ctx: ctx.clone(),
            window: win.clone(),
            toasts: toasts.clone(),
            root_stack: root_stack.clone(),
            split: split.clone(),
            panel_split: panel_split.clone(),
            nav: nav.clone(),
            sidebar: sidebar.clone(),
            player_bar: player_bar.clone(),
            lyrics_panel,
            queue_panel,
            panel_stack,
            banner,
            offline,
            offline_socket,
            fullscreen: None,
            we_fullscreened: false,
            panel: String::new(),
            current_page_id: "home".to_string(),
            current_params: NavParams::default(),
        }));

        let mw = Self {
            window: win.clone(),
            inner: Rc::clone(&inner),
        };

        // Sidebar callback を本物に接続 (サイドバー選択は常にルート差し替え)
        {
            let mw_c = mw.clone();
            *nav_cb.borrow_mut() = Some(Box::new(move |pid, params| {
                mw_c.navigate_inner(pid, params, true);
            }));
        }

        // AppContext の WindowHooks を接続
        {
            let mw_nav = mw.clone();
            let mw_toast = mw.clone();
            let mw_panel = mw.clone();
            let mw_fs = mw.clone();
            ctx.set_window_hooks(
                win.clone(),
                move |pid, params| mw_nav.navigate(pid, params),
                move |text, _uri| Some(mw_toast.toast(text)),
                move |name| mw_panel.toggle_panel(name),
                move |on| mw_fs.show_fullscreen(on),
            );
        }

        // Action: win.show-sidebar
        {
            let sp = split.clone();
            let act = gio::SimpleAction::new("show-sidebar", None);
            act.connect_activate(move |_, _| {
                sp.set_show_sidebar(!sp.shows_sidebar());
            });
            win.add_action(&act);
        }

        // キーボード操作 (Space = 再生/一時停止, Esc = フルスクリーン解除)
        {
            let mw_k = mw.clone();
            let keys = gtk::EventControllerKey::new();
            keys.set_propagation_phase(gtk::PropagationPhase::Capture);
            keys.connect_key_pressed(move |_, keyval, _, state| {
                if keyval == gdk::Key::Escape {
                    let in_fs = mw_k
                        .inner
                        .borrow()
                        .root_stack
                        .visible_child_name()
                        .as_deref()
                        == Some("fullscreen");
                    if in_fs {
                        mw_k.show_fullscreen(false);
                        return glib::Propagation::Stop;
                    }
                }
                if keyval == gdk::Key::space && state.is_empty() {
                    let focus = gtk::prelude::GtkWindowExt::focus(&mw_k.window);
                    if !is_text_input(focus.clone()) && !inside_popover(focus) {
                        mw_k.inner.borrow().ctx.store().toggle();
                        return glib::Propagation::Stop;
                    }
                }
                glib::Propagation::Proceed
            });
            win.add_controller(keys);
        }

        // 閉じる前にウィンドウサイズを保存
        {
            let ctx_c = ctx.clone();
            win.connect_close_request(move |w| {
                let state_rc = ctx_c.state();
                let mut st = state_rc.borrow_mut();
                st.window_maximized = w.is_maximized();
                if !w.is_maximized() {
                    let (dw, dh) = w.default_size();
                    if dw >= 360 {
                        st.window_width = dw;
                    }
                    if dh >= 300 {
                        st.window_height = dh;
                    }
                }
                st.save();
                glib::Propagation::Proceed
            });
        }

        // 接続状態の反映
        {
            let mw_c = mw.clone();
            ctx.store()
                .connect_connection_changed(move || mw_c.update_connection());
        }

        // 初期ページ & 右パネルの復元
        let init_pid = initial_page.unwrap_or_else(|| {
            let last = ctx.state().borrow().last_page.clone();
            if is_sidebar_page(&last) {
                last
            } else {
                "home".to_string()
            }
        });
        mw.navigate(&init_pid, NavParams::default());

        let saved_panel = ctx.state().borrow().right_panel.clone();
        if saved_panel == "lyrics" || saved_panel == "queue" {
            mw.show_panel(&saved_panel, false);
        }
        mw.update_connection();
        mw
    }

    pub fn navigate(&self, page_id: &str, params: NavParams) {
        self.navigate_inner(page_id, params, is_sidebar_page(page_id));
    }

    fn navigate_inner(&self, page_id: &str, params: NavParams, as_root: bool) {
        let key = page_key(page_id, &params);
        if !as_root {
            let nav = self.inner.borrow().nav.clone();
            if let Some(existing) = nav.find_page(&key) {
                if nav.visible_page().as_ref() != Some(&existing) {
                    let _ = nav.pop_to_page(&existing);
                }
                let sidebar = self.inner.borrow().sidebar.clone();
                sidebar.select_key(Some(&key));
                return;
            }
        }

        let ctx = self.inner.borrow().ctx.clone();
        let page = create_page(&ctx, page_id, &params);

        // サイドバーが畳まれているときにサイドバーボタンを HeaderBar へ足す
        if let Some(view) = page.child().and_downcast::<adw::ToolbarView>() {
            let mut child = view.first_child();
            while let Some(c) = child {
                if let Some(hb) = c.downcast_ref::<adw::HeaderBar>() {
                    let toggle_btn = gtk::Button::new();
                    toggle_btn.set_has_frame(false);
                    toggle_btn.set_tooltip_text(Some("サイドバーを表示"));
                    toggle_btn.set_child(Some(&SidebarGlyph::new(16)));
                    toggle_btn.set_action_name(Some("win.show-sidebar"));
                    let sp = self.inner.borrow().split.clone();
                    sp.bind_property("collapsed", &toggle_btn, "visible")
                        .sync_create()
                        .build();
                    hb.pack_start(&toggle_btn);
                    break;
                }
                child = c.next_sibling();
            }
        }

        let (nav, split, sidebar, state_rc) = {
            let mut b = self.inner.borrow_mut();
            b.current_page_id = page_id.to_string();
            b.current_params = params.clone();
            (
                b.nav.clone(),
                b.split.clone(),
                b.sidebar.clone(),
                b.ctx.state(),
            )
        };
        if as_root {
            nav.replace(&[page]);
            if split.is_collapsed() {
                split.set_show_sidebar(false);
            }
        } else {
            nav.push(&page);
        }
        sidebar.select_key(Some(&key));
        if is_sidebar_page(page_id) && page_id != "settings" {
            let mut st = state_rc.borrow_mut();
            st.last_page = page_id.to_string();
            st.save();
        }
    }

    pub fn refresh_current_page(&self) {
        let (pid, params, ctx) = {
            let b = self.inner.borrow();
            (
                b.current_page_id.clone(),
                b.current_params.clone(),
                b.ctx.clone(),
            )
        };
        ctx.catalog().invalidate(None);
        ctx.refresh_local_playlists(true, None);
        ctx.refresh_youtube_playlists(true);
        self.inner.borrow().sidebar.refresh();
        self.navigate_inner(&pid, params, true);
    }

    pub fn toast(&self, text: &str) -> adw::Toast {
        let toast = adw::Toast::new(text);
        toast.set_use_markup(false);
        toast.set_timeout(3);
        self.inner.borrow().toasts.add_toast(toast.clone());
        toast
    }

    pub fn toggle_panel(&self, name: &str) {
        let cur = self.inner.borrow().panel.clone();
        if name.is_empty() || cur == name {
            self.show_panel("", true);
        } else {
            self.show_panel(name, true);
        }
    }

    pub fn show_panel(&self, name: &str, save: bool) {
        let (panel_stack, panel_split, lyrics_panel, queue_panel, player_bar, state_rc) = {
            let mut b = self.inner.borrow_mut();
            b.panel = name.to_string();
            (
                b.panel_stack.clone(),
                b.panel_split.clone(),
                b.lyrics_panel.clone(),
                b.queue_panel.clone(),
                b.player_bar.clone(),
                b.ctx.state(),
            )
        };
        if name == "lyrics" || name == "queue" {
            panel_stack.set_visible_child_name(name);
            panel_split.set_show_sidebar(true);
            lyrics_panel.set_active(name == "lyrics");
            queue_panel.set_active(name == "queue");
        } else {
            panel_split.set_show_sidebar(false);
            lyrics_panel.set_active(false);
            queue_panel.set_active(false);
        }
        player_bar.set_panel(name);
        if save {
            let mut st = state_rc.borrow_mut();
            st.right_panel = name.to_string();
            st.save();
        }
    }

    pub fn show_fullscreen(&self, on: bool) {
        if on {
            let need_create = self.inner.borrow().fullscreen.is_none();
            if need_create {
                let (ctx, root_stack) = {
                    let b = self.inner.borrow();
                    (b.ctx.clone(), b.root_stack.clone())
                };
                let mw_c = self.clone();
                let fs = FullscreenPlayer::new(ctx, move || mw_c.show_fullscreen(false));
                root_stack.add_named(&fs.widget, Some("fullscreen"));
                self.inner.borrow_mut().fullscreen = Some(fs);
            }
            let (fs_opt, root_stack, window) = {
                let b = self.inner.borrow();
                (b.fullscreen.clone(), b.root_stack.clone(), b.window.clone())
            };
            if let Some(fs) = fs_opt {
                fs.set_active(true);
            }
            window.add_css_class("fullscreen-player");
            root_stack.set_visible_child_name("fullscreen");
            if !window.is_fullscreen() {
                self.inner.borrow_mut().we_fullscreened = true;
                window.fullscreen();
            }
        } else {
            let (fs_opt, root_stack, window, we_fs) = {
                let mut b = self.inner.borrow_mut();
                let we_fs = b.we_fullscreened;
                b.we_fullscreened = false;
                (
                    b.fullscreen.clone(),
                    b.root_stack.clone(),
                    b.window.clone(),
                    we_fs,
                )
            };
            if let Some(fs) = fs_opt {
                fs.set_active(false);
            }
            window.remove_css_class("fullscreen-player");
            root_stack.set_visible_child_name("main");
            if we_fs {
                window.unfullscreen();
            }
        }
    }

    fn update_connection(&self) {
        let b = self.inner.borrow();
        let store = b.ctx.store();
        let connected = store.connected();
        b.offline.set_visible(!connected);
        b.nav.set_opacity(if connected { 1.0 } else { 0.0 });
        b.nav.set_sensitive(connected);
        b.nav.set_can_target(connected);
        b.offline_socket.set_text(&b.ctx.client().socket_path());
        b.banner.set_revealed(connected && store.api() < 1);
    }
}

fn build_offline(ctx: &AppContext) -> (adw::ToolbarView, gtk::Label) {
    let view = adw::ToolbarView::new();
    view.add_css_class("music-offline");
    let header = adw::HeaderBar::new();
    header.add_css_class("music-offline-header");
    header.set_show_title(false);
    view.add_top_bar(&header);
    view.set_extend_content_to_top_edge(true);

    let (empty, desc, btn) = empty_state(
        "music-note-symbolic",
        "cliamp に接続できません",
        "cliamp が動いていないか、ソケットに繋がりません。",
        Some("cliamp を起動"),
    );
    empty.set_margin_bottom(BAR_HEIGHT + BAR_BOTTOM_MARGIN);

    let sock_lbl = gtk::Label::new(Some(&ctx.client().socket_path()));
    sock_lbl.add_css_class("music-offline-socket");
    sock_lbl.set_selectable(true);
    sock_lbl.set_wrap(true);
    empty.insert_child_after(&sock_lbl, Some(&desc));

    if let Some(b) = btn {
        let ctx_c = ctx.clone();
        b.connect_clicked(move |_| {
            let cmd_env = std::env::var("CLIAMP_MUSIC_START_COMMAND").ok();
            let res = if let Some(raw) = cmd_env.filter(|s| !s.trim().is_empty()) {
                Command::new("sh").args(["-c", &raw]).spawn()
            } else {
                Command::new("systemctl")
                    .args(["--user", "start", "cliamp.service"])
                    .spawn()
            };
            match res {
                Ok(_) => {
                    ctx_c.toast("cliamp を起動しています…");
                    ctx_c.client().poll_now();
                }
                Err(e) => {
                    log(&format!("cliamp を起動できませんでした: {e}"));
                    ctx_c.toast(&format!("cliamp を起動できませんでした: {e}"));
                }
            }
        });
    }

    view.set_content(Some(&empty));
    (view, sock_lbl)
}
