//! Dedicated single-instance X compose dialog window and WebKitGTK policy
//! guards for X Viewer (`org.nixos.XViewer`).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use webkit6::prelude::*;

use crate::core::{
    NavPolicy, classify_main_frame_response, classify_navigation_uri, is_x_url, parse_web_url,
    sanitized_user_agent,
};
use crate::presentation::{PRESENTATION_CSS, install_presentation_script};
use crate::style::strip_maximize_from_layout;

pub const COMPOSE_URL: &str = "https://x.com/compose/post";

pub fn is_ignorable_load_error(err: &glib::Error) -> bool {
    err.matches(webkit6::NetworkError::Cancelled)
        || err.matches(webkit6::PolicyError::FrameLoadInterruptedByPolicyChange)
}

fn apply_nav_policy<E>(decision: &webkit6::PolicyDecision, uri: &str, policy: NavPolicy, on_ext: &E)
where
    E: Fn(&str),
{
    match policy {
        NavPolicy::Use => decision.use_(),
        NavPolicy::IgnoreOnly => decision.ignore(),
        NavPolicy::OpenExternal => {
            decision.ignore();
            on_ext(uri);
        }
    }
}

pub fn install_webview_guards<F, E>(
    view: &webkit6::WebView,
    on_same_pane_url: F,
    on_open_external: E,
) where
    F: Fn(&webkit6::WebView, &str) + 'static,
    E: Fn(&str) + 'static,
{
    let on_same = Rc::new(on_same_pane_url);
    let on_ext = Rc::new(on_open_external);

    view.connect_permission_request(|_, req| {
        req.deny();
        true
    });

    view.connect_decide_policy(move |wv, decision, dtype| match dtype {
        webkit6::PolicyDecisionType::NavigationAction => {
            if let Some(nav) = decision.downcast_ref::<webkit6::NavigationPolicyDecision>() {
                if let Some(mut action) = nav.navigation_action() {
                    let is_link_click_no_frame =
                        action.navigation_type() == webkit6::NavigationType::LinkClicked
                            && action.frame_name().as_deref().map_or(true, str::is_empty);
                    if let Some(req) = action.request() {
                        let sec_fetch_dest = req
                            .http_headers()
                            .and_then(|h| h.one("Sec-Fetch-Dest"))
                            .map(|s| s.to_ascii_lowercase());
                        if let Some(uri) = req.uri() {
                            let policy = classify_navigation_uri(
                                uri.as_str(),
                                sec_fetch_dest.as_deref(),
                                is_link_click_no_frame,
                            );
                            apply_nav_policy(decision, uri.as_str(), policy, &*on_ext);
                            return true;
                        }
                    }
                }
            }
            false
        }
        webkit6::PolicyDecisionType::NewWindowAction => {
            decision.ignore();
            if let Some(nav) = decision.downcast_ref::<webkit6::NavigationPolicyDecision>() {
                if let Some(mut action) = nav.navigation_action() {
                    let user_gesture = action.is_user_gesture();
                    if let Some(req) = action.request() {
                        if let Some(uri) = req.uri() {
                            if is_x_url(uri.as_str()) {
                                on_same(wv, uri.as_str());
                            } else if user_gesture && parse_web_url(uri.as_str()).is_some() {
                                on_ext(uri.as_str());
                            }
                        }
                    }
                }
            }
            true
        }
        webkit6::PolicyDecisionType::Response => {
            if let Some(resp) = decision.downcast_ref::<webkit6::ResponsePolicyDecision>() {
                if !resp.is_main_frame_main_resource() {
                    return false;
                }
                if let Some(req) = resp.request() {
                    if let Some(uri) = req.uri() {
                        let policy = classify_main_frame_response(
                            uri.as_str(),
                            resp.is_mime_type_supported(),
                        );
                        apply_nav_policy(decision, uri.as_str(), policy, &*on_ext);
                        return true;
                    }
                }
            }
            false
        }
        _ => false,
    });
}

fn apply_webview_theme_bg(view: &webkit6::WebView, dark: bool) {
    let rgba = if dark {
        gtk::gdk::RGBA::new(0.063, 0.071, 0.094, 1.0)
    } else {
        gtk::gdk::RGBA::new(1.0, 1.0, 1.0, 1.0)
    };
    view.set_background_color(&rgba);
}

pub fn build_x_webview(session: &webkit6::NetworkSession) -> webkit6::WebView {
    let settings = webkit6::Settings::new();
    settings.set_enable_developer_extras(false);
    settings.set_enable_javascript(true);
    settings.set_enable_site_specific_quirks(true);
    settings.set_enable_html5_local_storage(true);
    settings.set_enable_html5_database(true);
    settings.set_javascript_can_open_windows_automatically(false);
    settings.set_allow_top_navigation_to_data_urls(false);
    settings.set_enable_back_forward_navigation_gestures(false);
    settings.set_enable_webgl(false);
    settings.set_enable_webaudio(false);
    settings.set_enable_page_cache(false);
    settings.set_enable_smooth_scrolling(true);
    let hw_policy = if std::env::var("GSK_RENDERER").as_deref() == Ok("cairo") {
        webkit6::HardwareAccelerationPolicy::Never
    } else {
        webkit6::HardwareAccelerationPolicy::Always
    };
    settings.set_hardware_acceleration_policy(hw_policy);
    settings.set_default_font_family("Sans");
    if let Some(raw_ua) = settings.user_agent() {
        if let Some(ua) = sanitized_user_agent(raw_ua.as_str()) {
            if ua != raw_ua.as_str() {
                settings.set_user_agent(Some(&ua));
            }
        }
    }

    let ucm = webkit6::UserContentManager::new();
    let sheet = webkit6::UserStyleSheet::new(
        PRESENTATION_CSS,
        webkit6::UserContentInjectedFrames::TopFrame,
        webkit6::UserStyleLevel::User,
        &[],
        &[],
    );
    ucm.add_style_sheet(&sheet);

    let view = webkit6::WebView::builder()
        .network_session(session)
        .settings(&settings)
        .user_content_manager(&ucm)
        .hexpand(true)
        .vexpand(true)
        .build();

    let style_mgr = adw::StyleManager::default();
    apply_webview_theme_bg(&view, style_mgr.is_dark());
    let weak_view = view.downgrade();
    let sig_id = style_mgr.connect_dark_notify(move |mgr| {
        if let Some(wv) = weak_view.upgrade() {
            apply_webview_theme_bg(&wv, mgr.is_dark());
        }
    });
    let sm_c = style_mgr.clone();
    let sig_cell = RefCell::new(Some(sig_id));
    view.connect_destroy(move |_| {
        if let Some(id) = sig_cell.borrow_mut().take() {
            sm_c.disconnect(id);
        }
    });

    view
}

pub struct ComposeState {
    pub window: adw::Window,
    pub view: webkit6::WebView,
    title_widget: adw::WindowTitle,
    error_bar: gtk::Box,
    error_label: gtk::Label,
    cover_box: gtk::Box,
    cover_spinner: gtk::Spinner,
    cover_label: gtk::Label,
    retry_btn: gtk::Button,
    reopen_btn: gtk::Button,
    failed: Rc<Cell<bool>>,
    ever_ready: Rc<Cell<bool>>,
    deadline: Rc<Cell<Instant>>,
    timer_id: RefCell<Option<glib::SourceId>>,
}

#[derive(Clone, Default)]
pub struct ComposeController {
    inner: Rc<RefCell<Option<Rc<ComposeState>>>>,
}

impl ComposeController {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_open(&self) -> bool {
        self.inner.borrow().is_some()
    }

    pub fn close_if_open(&self) {
        let st = self.inner.borrow().as_ref().cloned();
        if let Some(st) = st {
            st.window.close();
        }
    }

    pub fn reload_for_auth_change(&self) {
        let st = self.inner.borrow().as_ref().cloned();
        if let Some(st) = st {
            Self::navigate(&st, COMPOSE_URL);
            st.title_widget
                .set_subtitle("ログイン状態が変わったため、投稿画面を再読み込みしました。");
            st.error_bar.set_visible(false);
        }
    }

    fn say(
        st: &ComposeState,
        message: &str,
        error: bool,
        retry: bool,
        reopen: bool,
        show_page: bool,
    ) {
        st.title_widget.set_subtitle(message);
        if error {
            st.error_label.set_text(message);
            st.error_bar.set_visible(true);
        } else {
            st.error_bar.set_visible(false);
        }
        st.cover_label.set_text(message);
        let spinning = !show_page && !error && !reopen;
        st.cover_spinner.set_spinning(spinning);
        st.cover_spinner.set_visible(spinning);
        st.retry_btn.set_visible(retry);
        st.reopen_btn.set_visible(reopen);
        st.cover_box.set_visible(!show_page);
    }

    fn navigate(st: &ComposeState, url: &str) {
        if !is_x_url(url) {
            return;
        }
        st.failed.set(false);
        st.ever_ready.set(false);
        st.deadline.set(Instant::now() + Duration::from_secs(15));
        Self::say(st, "読み込み中…", false, false, false, false);
        if !st.view.is_web_process_responsive() {
            st.view.terminate_web_process();
        }
        st.view.load_uri(url);
    }

    fn check(st: &Rc<ComposeState>) {
        if st.failed.get() || !st.view.is_web_process_responsive() {
            st.cover_box.set_visible(true);
            return;
        }
        let st_c = Rc::clone(st);
        let script = install_presentation_script("compose-window");
        st.view
            .evaluate_javascript(&script, None, None, gio::Cancellable::NONE, move |res| {
                if st_c.failed.get() {
                    st_c.cover_box.set_visible(true);
                    return;
                }
                let result = match res {
                    Ok(val) => val.to_str().to_string(),
                    Err(_) => "waiting".to_string(),
                };
                match result.as_str() {
                    "ready" => {
                        st_c.ever_ready.set(true);
                        Self::say(&st_c, "Xの公式投稿画面です。", false, false, false, true);
                    }
                    "editing" => {
                        Self::say(&st_c, "Xの公式投稿画面です。", false, false, false, true);
                    }
                    "login" => {
                        Self::say(
                            &st_c,
                            "Xにログインしていません。「おすすめ」列でログインしてから「投稿」を開き直してください。",
                            true,
                            false,
                            false,
                            false,
                        );
                    }
                    "page" => {
                        Self::say(
                            &st_c,
                            "このページでは投稿できません。",
                            true,
                            true,
                            false,
                            false,
                        );
                    }
                    "waiting" => {
                        if !st_c.ever_ready.get() && Instant::now() > st_c.deadline.get() {
                            Self::say(
                                &st_c,
                                "投稿画面を開けませんでした。「再試行」で読み込み直してください。",
                                true,
                                true,
                                false,
                                false,
                            );
                        } else if st_c.ever_ready.get() {
                            Self::say(&st_c, "Xの公式投稿画面です。", false, false, false, true);
                        } else {
                            Self::say(&st_c, "読み込み中…", false, false, false, false);
                        }
                    }
                    _ => {
                        if st_c.ever_ready.get() {
                            Self::say(
                                &st_c,
                                "投稿画面を閉じました。もう一度投稿する場合は「もう一度投稿」を押してください。",
                                false,
                                false,
                                true,
                                false,
                            );
                        } else if Instant::now() > st_c.deadline.get() {
                            Self::say(
                                &st_c,
                                "投稿画面を開けませんでした。「再試行」で読み込み直してください。",
                                true,
                                true,
                                false,
                                false,
                            );
                        } else {
                            Self::say(&st_c, "読み込み中…", false, false, false, false);
                        }
                    }
                }
            });
    }

    pub fn open(
        &self,
        parent: &adw::ApplicationWindow,
        session: &webkit6::NetworkSession,
        open_external: Rc<dyn Fn(&str)>,
        smoke_skip_remote: bool,
    ) {
        if let Some(existing) = self.inner.borrow().as_ref().cloned() {
            existing.window.unminimize();
            existing.window.present();
            return;
        }

        let win = adw::Window::builder()
            .title("投稿")
            .default_width(600)
            .default_height(720)
            .transient_for(parent)
            .build();
        win.set_size_request(420, 400);
        win.add_css_class("compose-root");

        let header = adw::HeaderBar::new();
        header.add_css_class("xviewer-compose-header");
        if let Some(gtk_settings) = gtk::Settings::default() {
            let layout = gtk_settings
                .gtk_decoration_layout()
                .map(|s| s.to_string())
                .unwrap_or_else(|| "close,minimize,maximize:".to_string());
            header.set_decoration_layout(Some(&strip_maximize_from_layout(&layout)));
        }

        let title_widget = adw::WindowTitle::new("投稿", "読み込み中…");
        header.set_title_widget(Some(&title_widget));

        let retry_btn = gtk::Button::with_label("再試行");
        retry_btn.add_css_class("suggested-action");
        retry_btn.add_css_class("pill");
        retry_btn.add_css_class("xviewer-btn");
        retry_btn.set_valign(gtk::Align::Center);
        retry_btn.set_visible(false);
        header.pack_end(&retry_btn);

        let reopen_btn = gtk::Button::with_label("もう一度投稿");
        reopen_btn.add_css_class("suggested-action");
        reopen_btn.add_css_class("pill");
        reopen_btn.add_css_class("xviewer-btn");
        reopen_btn.set_valign(gtk::Align::Center);
        reopen_btn.set_visible(false);
        header.pack_end(&reopen_btn);

        let error_bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        error_bar.add_css_class("xviewer-compose-error-bar");
        error_bar.set_visible(false);
        let error_label = gtk::Label::new(None);
        error_label.set_xalign(0.0);
        error_label.set_hexpand(true);
        error_label.set_wrap(true);
        error_label.add_css_class("xviewer-notice");
        error_label.add_css_class("xviewer-notice-error");
        error_bar.append(&error_label);

        let view = build_x_webview(session);

        let overlay = gtk::Overlay::new();
        overlay.set_hexpand(true);
        overlay.set_vexpand(true);
        overlay.set_child(Some(&view));

        let cover_box = gtk::Box::new(gtk::Orientation::Vertical, 12);
        cover_box.set_hexpand(true);
        cover_box.set_vexpand(true);
        cover_box.set_halign(gtk::Align::Fill);
        cover_box.set_valign(gtk::Align::Fill);
        cover_box.add_css_class("xviewer-compose-cover");

        let cover_inner = gtk::Box::new(gtk::Orientation::Vertical, 10);
        cover_inner.set_halign(gtk::Align::Center);
        cover_inner.set_valign(gtk::Align::Center);
        cover_inner.set_vexpand(true);
        let cover_spinner = gtk::Spinner::new();
        cover_spinner.set_size_request(28, 28);
        cover_spinner.set_spinning(true);
        cover_inner.append(&cover_spinner);

        let cover_label = gtk::Label::new(Some("読み込み中…"));
        cover_label.set_justify(gtk::Justification::Center);
        cover_label.set_wrap(true);
        cover_label.add_css_class("xviewer-placeholder");
        cover_inner.append(&cover_label);
        cover_box.append(&cover_inner);

        overlay.add_overlay(&cover_box);

        let toolbar_view = adw::ToolbarView::builder()
            .top_bar_style(adw::ToolbarStyle::Flat)
            .build();
        toolbar_view.add_top_bar(&header);
        toolbar_view.add_top_bar(&error_bar);
        toolbar_view.set_content(Some(&overlay));
        win.set_content(Some(&toolbar_view));

        let state = Rc::new(ComposeState {
            window: win.clone(),
            view: view.clone(),
            title_widget,
            error_bar,
            error_label,
            cover_box,
            cover_spinner,
            cover_label,
            retry_btn: retry_btn.clone(),
            reopen_btn: reopen_btn.clone(),
            failed: Rc::new(Cell::new(false)),
            ever_ready: Rc::new(Cell::new(false)),
            deadline: Rc::new(Cell::new(Instant::now() + Duration::from_secs(15))),
            timer_id: RefCell::new(None),
        });

        *self.inner.borrow_mut() = Some(Rc::clone(&state));

        {
            let st = Rc::clone(&state);
            retry_btn.connect_clicked(move |_| Self::navigate(&st, COMPOSE_URL));
        }
        {
            let st = Rc::clone(&state);
            reopen_btn.connect_clicked(move |_| Self::navigate(&st, COMPOSE_URL));
        }

        {
            let st_nav = Rc::clone(&state);
            let ext_c = Rc::clone(&open_external);
            install_webview_guards(
                &view,
                move |_, uri| Self::navigate(&st_nav, uri),
                move |uri| ext_c(uri),
            );
        }

        {
            let st = Rc::clone(&state);
            view.connect_load_changed(move |_, event| match event {
                webkit6::LoadEvent::Started => {
                    st.failed.set(false);
                    Self::say(&st, "読み込み中…", false, false, false, false);
                }
                webkit6::LoadEvent::Committed | webkit6::LoadEvent::Finished => {
                    if !st.failed.get() {
                        Self::check(&st);
                    }
                }
                _ => {}
            });
        }
        {
            let st = Rc::clone(&state);
            view.connect_uri_notify(move |_| Self::check(&st));
        }
        {
            let st = Rc::clone(&state);
            view.connect_is_web_process_responsive_notify(move |wv| {
                if !wv.is_web_process_responsive() {
                    Self::say(
                        &st,
                        "投稿画面の応答がありません。「再試行」を押してください。",
                        true,
                        true,
                        false,
                        false,
                    );
                }
            });
        }
        {
            let st = Rc::clone(&state);
            view.connect_load_failed(move |_, _, _, err| {
                if is_ignorable_load_error(err) {
                    return true;
                }
                st.failed.set(true);
                Self::say(
                    &st,
                    "接続できません。「再試行」で読み込み直してください。",
                    true,
                    true,
                    false,
                    false,
                );
                true
            });
        }
        {
            let st = Rc::clone(&state);
            view.connect_web_process_terminated(move |_, reason| {
                if reason == webkit6::WebProcessTerminationReason::TerminatedByApi {
                    return;
                }
                st.failed.set(true);
                Self::say(
                    &st,
                    "投稿画面が停止しました。「再試行」で読み込み直してください。",
                    true,
                    true,
                    false,
                    false,
                );
            });
        }

        let key_ctrl = gtk::EventControllerKey::new();
        key_ctrl.set_propagation_phase(gtk::PropagationPhase::Capture);
        {
            let st = Rc::clone(&state);
            key_ctrl.connect_key_pressed(move |_, key, _, mods| {
                let is_ctrl = mods.contains(gtk::gdk::ModifierType::CONTROL_MASK);
                if is_ctrl && matches!(key, gtk::gdk::Key::r | gtk::gdk::Key::R) {
                    Self::navigate(&st, COMPOSE_URL);
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
        }
        win.add_controller(key_ctrl);

        let tid = glib::timeout_add_local(Duration::from_millis(1500), {
            let weak_st = Rc::downgrade(&state);
            move || {
                let Some(st) = weak_st.upgrade() else {
                    return glib::ControlFlow::Break;
                };
                if !smoke_skip_remote && st.view.is_web_process_responsive() && !st.view.is_loading() {
                    Self::check(&st);
                }
                glib::ControlFlow::Continue
            }
        });
        *state.timer_id.borrow_mut() = Some(tid);

        {
            let controller = self.clone();
            let weak_st = Rc::downgrade(&state);
            win.connect_close_request(move |_| {
                if let Some(st) = weak_st.upgrade() {
                    if let Some(id) = st.timer_id.borrow_mut().take() {
                        id.remove();
                    }
                }
                *controller.inner.borrow_mut() = None;
                glib::Propagation::Proceed
            });
        }

        win.present();
        if !smoke_skip_remote {
            view.load_uri(COMPOSE_URL);
        }
    }
}
