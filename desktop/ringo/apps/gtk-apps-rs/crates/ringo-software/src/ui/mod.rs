//! Main window, navigation controller, sidebar, and background task orchestration.

pub mod category;
pub mod detail;
pub mod discover;
pub mod lists;
pub mod widgets;

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use adw::prelude::*;

use crate::appstream;
use crate::declarative::{self, DeclarativeOp, SecretPassword};
use crate::flatpak;
use crate::flathub;
use crate::model::{
    ActiveTask, AppEntry, AppPrefs, CatalogSnapshot, FirmwareUpdate, FlathubCollections,
    InstallScope, StoreCategory, TaskKind, UpdateItem,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NavRoute {
    Discover,
    Category(StoreCategory),
    Installed,
    Updates,
    Search(String),
}

#[derive(Clone, Debug)]
pub enum LaunchTarget {
    Default,
    Updates,
    Search(String),
    Details(String),
    InstallFile(String),
}

pub struct StoreController {
    pub window: adw::ApplicationWindow,
    pub toast_overlay: adw::ToastOverlay,
    pub split_view: adw::OverlaySplitView,
    pub nav_view: adw::NavigationView,
    pub content_bin: adw::Bin,
    pub search_entry: gtk::SearchEntry,
    pub nav_list: gtk::ListBox,
    pub installed_badge: gtk::Label,
    pub updates_badge: gtk::Label,
    pub task_pill: gtk::Box,
    pub task_label: gtk::Label,
    pub catalog: RefCell<CatalogSnapshot>,
    pub prefs: RefCell<AppPrefs>,
    pub route: RefCell<NavRoute>,
    pub last_non_search_route: RefCell<NavRoute>,
    pub active_detail_id: RefCell<Option<String>>,
    pub active_task: RefCell<Option<ActiveTask>>,
    pub cancel_flag: RefCell<Option<Arc<AtomicBool>>>,
    pub loading_initial: Cell<bool>,
    pub pending_target: RefCell<Option<LaunchTarget>>,
    suppress_nav_signal: Cell<bool>,
}

impl StoreController {
    pub fn build(
        app: &adw::Application,
        initial_target: LaunchTarget,
        smoke_test: bool,
    ) -> Rc<Self> {
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("ソフトウェア")
            .default_width(1180)
            .default_height(780)
            .width_request(720)
            .height_request(500)
            .build();
        window.add_css_class("app-store-window");

        // Breakpoint for responsive narrow layout
        let bp = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
            adw::BreakpointConditionLengthType::MaxWidth,
            780.0,
            adw::LengthUnit::Px,
        ));

        let split_view = adw::OverlaySplitView::new();
        split_view.add_css_class("app-store-split");
        split_view.set_min_sidebar_width(232.0);
        split_view.set_max_sidebar_width(248.0);
        split_view.set_sidebar_width_fraction(0.20);
        bp.add_setter(&split_view, "collapsed", Some(&true.to_value()));
        window.add_breakpoint(bp);

        // ------------------------------------------------------------ Sidebar
        let sidebar_shell = app_common::make_box(true, 0, "app-store-sidebar-shell");
        let sidebar_tv = adw::ToolbarView::new();
        sidebar_tv.add_css_class("app-store-sidebar");
        sidebar_tv.set_vexpand(true);
        sidebar_tv.set_hexpand(true);
        sidebar_tv.set_overflow(gtk::Overflow::Hidden);

        let sb_header = adw::HeaderBar::new();
        sb_header.set_show_title(false);
        sb_header.set_show_end_title_buttons(false);
        sb_header.add_css_class("app-store-sidebar-header");
        split_view
            .bind_property("collapsed", &sb_header, "show-start-title-buttons")
            .transform_to(|_, collapsed: bool| Some((!collapsed).to_value()))
            .sync_create()
            .build();
        sidebar_tv.add_top_bar(&sb_header);

        let sb_body = app_common::make_box(true, 0, "");

        let search_entry = gtk::SearchEntry::new();
        search_entry.set_placeholder_text(Some("検索"));
        search_entry.set_tooltip_text(Some("アプリを検索 (Ctrl+F)"));
        search_entry.set_hexpand(true);
        search_entry.set_halign(gtk::Align::Fill);
        search_entry.set_width_chars(1);
        search_entry.set_max_width_chars(1);
        search_entry.add_css_class("app-store-search");
        sb_body.append(&search_entry);

        let nav_scroll = gtk::ScrolledWindow::new();
        nav_scroll.set_vexpand(true);
        nav_scroll.set_hscrollbar_policy(gtk::PolicyType::Never);

        let nav_list = gtk::ListBox::new();
        nav_list.set_selection_mode(gtk::SelectionMode::Single);
        nav_list.add_css_class("app-store-nav");

        let make_nav_row = |icon_name: &str, title: &str, badge: Option<&gtk::Label>| {
            let row_box = app_common::make_box(false, 10, "");
            row_box.set_valign(gtk::Align::Center);
            let icon = gtk::Image::from_icon_name(icon_name);
            icon.add_css_class("app-store-nav-icon");
            row_box.append(&icon);
            let lbl = app_common::make_label(title, "app-store-nav-label", false, false, true);
            lbl.set_hexpand(true);
            lbl.set_max_width_chars(1);
            row_box.append(&lbl);
            if let Some(b) = badge {
                row_box.append(b);
            }
            let row = gtk::ListBoxRow::new();
            row.set_child(Some(&row_box));
            row
        };

        let installed_badge = gtk::Label::new(None);
        installed_badge.add_css_class("app-store-badge");
        installed_badge.set_visible(false);

        let updates_badge = gtk::Label::new(None);
        updates_badge.add_css_class("app-store-badge");
        updates_badge.add_css_class("accent-badge");
        updates_badge.set_visible(false);

        nav_list.append(&make_nav_row("app-store-discover-symbolic", "見つける", None));
        for cat in StoreCategory::SIDEBAR {
            nav_list.append(&make_nav_row(cat.icon_name(), cat.title(), None));
        }

        // Visual separator row (index 7)
        let sep_row = gtk::ListBoxRow::new();
        sep_row.set_selectable(false);
        sep_row.set_activatable(false);
        sep_row.add_css_class("app-store-nav-sep-row");
        let sep = gtk::Separator::new(gtk::Orientation::Horizontal);
        sep.add_css_class("app-store-nav-sep");
        sep.set_valign(gtk::Align::Center);
        sep.set_vexpand(false);
        sep_row.set_child(Some(&sep));
        nav_list.append(&sep_row);

        // Installed (index 8) & Updates (index 9)
        nav_list.append(&make_nav_row(
            "app-store-installed-symbolic",
            "インストール済み",
            Some(&installed_badge),
        ));
        nav_list.append(&make_nav_row(
            "app-store-updates-symbolic",
            "アップデート",
            Some(&updates_badge),
        ));

        if let Some(first_row) = nav_list.row_at_index(0) {
            nav_list.select_row(Some(&first_row));
        }

        nav_scroll.set_child(Some(&nav_list));
        sb_body.append(&nav_scroll);

        // Bottom Account / Settings menu button
        let account_btn = gtk::MenuButton::new();
        account_btn.add_css_class("app-store-account");
        account_btn.set_direction(gtk::ArrowType::Up);
        account_btn.set_tooltip_text(Some("アカウントと設定"));

        let user_name = current_user_display_name();
        let acc_box = app_common::make_box(false, 10, "");
        acc_box.set_valign(gtk::Align::Center);
        let avatar = adw::Avatar::new(30, Some(&user_name), true);
        if let Some(tex) = load_user_avatar() {
            avatar.set_custom_image(Some(&tex));
        }
        acc_box.append(&avatar);
        let acc_text = app_common::make_box(true, 0, "");
        acc_text.set_hexpand(true);
        let acc_name_lbl = app_common::make_label(
            &user_name,
            "app-store-nav-label",
            false,
            false,
            true,
        );
        acc_name_lbl.set_max_width_chars(1);
        acc_text.append(&acc_name_lbl);
        let acc_sub_lbl = app_common::make_label(
            "Ringo App Store",
            "app-store-lockup-sub",
            false,
            false,
            true,
        );
        acc_sub_lbl.set_max_width_chars(1);
        acc_text.append(&acc_sub_lbl);
        acc_box.append(&acc_text);
        account_btn.set_child(Some(&acc_box));
        let account_footer = app_common::make_box(true, 0, "app-store-account-footer");
        account_footer.append(&account_btn);
        sidebar_tv.add_bottom_bar(&account_footer);

        sidebar_tv.set_content(Some(&sb_body));
        sidebar_shell.append(&sidebar_tv);
        split_view.set_sidebar(Some(&sidebar_shell));

        // ------------------------------------------------------------ Main Content
        let nav_view = adw::NavigationView::new();
        let root_tv = adw::ToolbarView::new();

        let content_header = adw::HeaderBar::new();
        content_header.set_show_title(false);
        content_header.add_css_class("app-store-content-header");
        split_view
            .bind_property("collapsed", &content_header, "show-start-title-buttons")
            .sync_create()
            .build();

        // Sidebar reveal toggle button (when collapsed)
        let toggle_sb = gtk::ToggleButton::new();
        toggle_sb.set_icon_name("sidebar-show-symbolic");
        toggle_sb.add_css_class("app-store-glass-btn");
        toggle_sb.set_tooltip_text(Some("サイドバーを表示"));
        split_view
            .bind_property("collapsed", &toggle_sb, "visible")
            .sync_create()
            .build();
        split_view
            .bind_property("show-sidebar", &toggle_sb, "active")
            .bidirectional()
            .sync_create()
            .build();
        content_header.pack_start(&toggle_sb);

        // Live task progress pill
        let task_pill = app_common::make_box(false, 8, "app-store-task-pill");
        task_pill.set_valign(gtk::Align::Center);
        task_pill.set_visible(false);
        let task_spinner = gtk::Spinner::new();
        task_spinner.start();
        task_pill.append(&task_spinner);
        let task_label = app_common::make_label("", "", false, false, true);
        task_label.set_max_width_chars(30);
        task_pill.append(&task_label);
        let task_cancel = gtk::Button::from_icon_name("process-stop-symbolic");
        task_cancel.add_css_class("flat");
        task_cancel.set_tooltip_text(Some("キャンセル"));
        task_pill.append(&task_cancel);
        content_header.pack_end(&task_pill);

        // Refresh button
        let refresh_btn = gtk::Button::from_icon_name("view-refresh-symbolic");
        refresh_btn.add_css_class("app-store-glass-btn");
        refresh_btn.set_tooltip_text(Some("カタログを更新 (Ctrl+R)"));
        content_header.pack_end(&refresh_btn);

        root_tv.add_top_bar(&content_header);

        let content_bin = adw::Bin::new();
        content_bin.set_vexpand(true);
        content_bin.set_hexpand(true);
        root_tv.set_content(Some(&content_bin));

        let root_page = adw::NavigationPage::new(&root_tv, "ソフトウェア");
        root_page.set_tag(Some("root"));
        nav_view.add(&root_page);

        let toast_overlay = adw::ToastOverlay::new();
        toast_overlay.set_child(Some(&nav_view));
        split_view.set_content(Some(&toast_overlay));
        window.set_content(Some(&split_view));

        let ctrl = Rc::new(Self {
            window,
            toast_overlay,
            split_view,
            nav_view,
            content_bin,
            search_entry,
            nav_list,
            installed_badge,
            updates_badge,
            task_pill,
            task_label,
            catalog: RefCell::new(CatalogSnapshot::default()),
            prefs: RefCell::new(flatpak::load_prefs()),
            route: RefCell::new(NavRoute::Discover),
            last_non_search_route: RefCell::new(NavRoute::Discover),
            active_detail_id: RefCell::new(None),
            active_task: RefCell::new(None),
            cancel_flag: RefCell::new(None),
            loading_initial: Cell::new(!smoke_test),
            pending_target: RefCell::new(Some(initial_target)),
            suppress_nav_signal: Cell::new(false),
        });

        // Wire account popover menu
        let acc_pop = gtk::Popover::new();
        let acc_menu_box = app_common::make_box(true, 2, "app-store-popover-menu");

        let add_menu_btn = |label: &str, cb: Box<dyn Fn()>| {
            let b = gtk::Button::new();
            b.add_css_class("flat");
            b.set_halign(gtk::Align::Fill);
            let lbl = app_common::make_label(label, "", false, false, true);
            lbl.set_halign(gtk::Align::Fill);
            b.set_child(Some(&lbl));
            let p_c = acc_pop.clone();
            b.connect_clicked(move |_| {
                p_c.popdown();
                cb();
            });
            acc_menu_box.append(&b);
        };

        {
            let c = Rc::clone(&ctrl);
            add_menu_btn("カタログを更新…", Box::new(move || c.refresh_catalog_from_network()));
        }
        {
            let c = Rc::clone(&ctrl);
            add_menu_btn(
                "ソフトウェアリポジトリ…",
                Box::new(move || widgets::show_repositories_dialog(&c)),
            );
        }
        {
            let c = Rc::clone(&ctrl);
            add_menu_btn(
                "環境設定…",
                Box::new(move || widgets::show_preferences_dialog(&c)),
            );
        }
        acc_menu_box.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        {
            let w = ctrl.window.clone();
            add_menu_btn(
                "ソフトウェアについて",
                Box::new(move || widgets::show_about_dialog(&w)),
            );
        }
        acc_pop.set_child(Some(&acc_menu_box));
        account_btn.set_popover(Some(&acc_pop));

        // Wire sidebar navigation selection
        {
            let c = Rc::clone(&ctrl);
            ctrl.nav_list.connect_row_selected(move |_, row| {
                if c.suppress_nav_signal.get() {
                    return;
                }
                let Some(row) = row else {
                    return;
                };
                let idx = row.index();
                let target = match idx {
                    0 => Some(NavRoute::Discover),
                    1..=6 => StoreCategory::SIDEBAR
                        .get((idx - 1) as usize)
                        .copied()
                        .map(NavRoute::Category),
                    8 => Some(NavRoute::Installed),
                    9 => Some(NavRoute::Updates),
                    _ => None,
                };
                if let Some(route) = target {
                    if !c.search_entry.text().is_empty() {
                        c.search_entry.set_text("");
                    }
                    c.navigate(route);
                }
            });
        }

        // Wire debounced live search
        let search_timer: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
        {
            let c = Rc::clone(&ctrl);
            let timer = Rc::clone(&search_timer);
            ctrl.search_entry.connect_search_changed(move |entry| {
                if let Some(id) = timer.borrow_mut().take() {
                    id.remove();
                }
                let q = entry.text().trim().to_string();
                let c2 = Rc::clone(&c);
                let timer2 = Rc::clone(&timer);
                let sid = glib::timeout_add_local_once(Duration::from_millis(140), move || {
                    timer2.borrow_mut().take();
                    if q.is_empty() {
                        let prev = c2.last_non_search_route.borrow().clone();
                        if matches!(*c2.route.borrow(), NavRoute::Search(_)) {
                            c2.navigate(prev);
                        }
                    } else {
                        c2.navigate(NavRoute::Search(q));
                    }
                });
                *timer.borrow_mut() = Some(sid);
            });
        }
        {
            let c = Rc::clone(&ctrl);
            ctrl.search_entry.connect_stop_search(move |entry| {
                entry.set_text("");
                let prev = c.last_non_search_route.borrow().clone();
                c.navigate(prev);
            });
        }

        // Wire refresh & cancel buttons
        {
            let c = Rc::clone(&ctrl);
            refresh_btn.connect_clicked(move |_| c.refresh_catalog_from_network());
        }
        {
            let c = Rc::clone(&ctrl);
            task_cancel.connect_clicked(move |_| c.cancel_active_task());
        }

        // Track when user pops back from detail page
        {
            let c = Rc::clone(&ctrl);
            ctrl.nav_view.connect_popped(move |nv, _| {
                if nv.visible_page().and_then(|p| p.tag()).as_deref() == Some("root") {
                    *c.active_detail_id.borrow_mut() = None;
                }
            });
        }

        // Keyboard shortcuts
        let key_ctrl = gtk::EventControllerKey::new();
        {
            let c = Rc::clone(&ctrl);
            key_ctrl.connect_key_pressed(move |_, key, _, mods| {
                let ctrl_mod = mods.contains(gtk::gdk::ModifierType::CONTROL_MASK);
                let alt_mod = mods.contains(gtk::gdk::ModifierType::ALT_MASK);
                if ctrl_mod {
                    match key {
                        gtk::gdk::Key::f | gtk::gdk::Key::F => {
                            c.search_entry.grab_focus();
                            return glib::Propagation::Stop;
                        }
                        gtk::gdk::Key::r | gtk::gdk::Key::R => {
                            c.refresh_catalog_from_network();
                            return glib::Propagation::Stop;
                        }
                        gtk::gdk::Key::comma => {
                            widgets::show_preferences_dialog(&c);
                            return glib::Propagation::Stop;
                        }
                        gtk::gdk::Key::period => {
                            widgets::show_repositories_dialog(&c);
                            return glib::Propagation::Stop;
                        }
                        gtk::gdk::Key::q | gtk::gdk::Key::Q => {
                            c.window.close();
                            return glib::Propagation::Stop;
                        }
                        _ => {}
                    }
                }
                if alt_mod {
                    match key {
                        gtk::gdk::Key::_1 => {
                            c.navigate(NavRoute::Discover);
                            return glib::Propagation::Stop;
                        }
                        gtk::gdk::Key::_2 => {
                            c.navigate(NavRoute::Installed);
                            return glib::Propagation::Stop;
                        }
                        gtk::gdk::Key::_3 => {
                            c.navigate(NavRoute::Updates);
                            return glib::Propagation::Stop;
                        }
                        gtk::gdk::Key::Left => {
                            if c.active_detail_id.borrow().is_some() {
                                c.nav_view.pop();
                                return glib::Propagation::Stop;
                            }
                        }
                        _ => {}
                    }
                }
                if key == gtk::gdk::Key::Escape && c.active_detail_id.borrow().is_some() {
                    c.nav_view.pop();
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
        }
        ctrl.window.add_controller(key_ctrl);

        // Show initial loading skeleton or render immediately in smoke-test mode
        if smoke_test {
            ctrl.catalog.borrow_mut().collections = flathub::fallback_collections();
            ctrl.refresh_current_view();
        } else {
            ctrl.show_loading_placeholder();
            ctrl.reload_state_async(true);
        }

        ctrl
    }

    fn show_loading_placeholder(&self) {
        let box_v = app_common::make_box(true, 14, "");
        box_v.set_halign(gtk::Align::Center);
        box_v.set_valign(gtk::Align::Center);
        box_v.set_vexpand(true);
        let sp = gtk::Spinner::new();
        sp.set_size_request(36, 36);
        sp.start();
        box_v.append(&sp);
        let lbl = app_common::make_label(
            "App Store カタログを読み込み中…",
            "app-store-page-subtitle",
            false,
            false,
            false,
        );
        box_v.append(&lbl);
        self.content_bin.set_child(Some(&box_v));
    }

    pub fn navigate(self: &Rc<Self>, route: NavRoute) {
        if !matches!(route, NavRoute::Search(_)) {
            *self.last_non_search_route.borrow_mut() = route.clone();
        }
        *self.route.borrow_mut() = route.clone();

        // Pop detail view if currently on one
        if self.active_detail_id.borrow().is_some() {
            self.nav_view.pop_to_tag("root");
            *self.active_detail_id.borrow_mut() = None;
        }

        // Sync sidebar row selection
        let target_idx = match &route {
            NavRoute::Discover => Some(0),
            NavRoute::Category(cat) => StoreCategory::SIDEBAR
                .iter()
                .position(|c| c == cat)
                .map(|i| (i + 1) as i32),
            NavRoute::Installed => Some(8),
            NavRoute::Updates => Some(9),
            NavRoute::Search(_) => None,
        };
        self.suppress_nav_signal.set(true);
        if let Some(idx) = target_idx {
            if let Some(row) = self.nav_list.row_at_index(idx) {
                self.nav_list.select_row(Some(&row));
            }
        } else {
            self.nav_list.unselect_all();
        }
        self.suppress_nav_signal.set(false);

        if self.split_view.is_collapsed() {
            self.split_view.set_show_sidebar(false);
        }

        self.refresh_current_view();
    }

    pub fn refresh_current_view(self: &Rc<Self>) {
        if self.loading_initial.get() {
            return;
        }
        let route = self.route.borrow().clone();
        let page: gtk::Widget = match route {
            NavRoute::Discover => discover::build_discover_page(self),
            NavRoute::Category(cat) => category::build_category_page(cat, self),
            NavRoute::Installed => lists::build_installed_page(self),
            NavRoute::Updates => lists::build_updates_page(self),
            NavRoute::Search(ref q) => lists::build_search_page(q, self),
        };
        self.content_bin.set_child(Some(&page));

        // If a product detail page is currently visible, rebuild it in place to reflect state/progress
        if let Some(ref detail_id) = self.active_detail_id.borrow().clone() {
            self.rebuild_open_detail(detail_id);
        }
    }

    pub fn open_app_detail(self: &Rc<Self>, app_id: &str) {
        let app = {
            let snap = self.catalog.borrow();
            snap.get(app_id).cloned().or_else(|| {
                snap.installed.get(app_id).map(|inst| AppEntry {
                    id: inst.id.clone(),
                    name: if inst.name.is_empty() {
                        inst.id.clone()
                    } else {
                        inst.name.clone()
                    },
                    remote: inst.origin.clone(),
                    stock_icon: Some(inst.id.clone()),
                    ..Default::default()
                })
            })
        };

        let Some(app) = app else {
            self.show_toast(&format!("アプリ {app_id} はカタログに見つかりませんでした"));
            return;
        };

        let tv = adw::ToolbarView::new();
        let hb = adw::HeaderBar::new();
        hb.set_show_title(false);
        hb.add_css_class("app-store-content-header");
        self.split_view
            .bind_property("collapsed", &hb, "show-start-title-buttons")
            .sync_create()
            .build();
        tv.add_top_bar(&hb);

        let body = detail::build_detail_page(&app, self);
        tv.set_content(Some(&body));

        let page = adw::NavigationPage::new(&tv, &app.name);
        page.set_tag(Some("detail"));

        if self.active_detail_id.borrow().is_some() {
            self.nav_view.pop_to_tag("root");
        }
        *self.active_detail_id.borrow_mut() = Some(app.id.clone());
        self.nav_view.push(&page);
    }

    fn rebuild_open_detail(self: &Rc<Self>, app_id: &str) {
        let Some(page) = self.nav_view.find_page("detail") else {
            return;
        };
        let Some(tv) = page.child().and_then(|c| c.downcast::<adw::ToolbarView>().ok()) else {
            return;
        };
        let app = {
            let snap = self.catalog.borrow();
            snap.get(app_id).cloned()
        };
        if let Some(app) = app {
            let body = detail::build_detail_page(&app, self);
            tv.set_content(Some(&body));
        }
    }

    pub fn handle_launch_target(self: &Rc<Self>, target: LaunchTarget) {
        match target {
            LaunchTarget::Default => {}
            LaunchTarget::Updates => self.navigate(NavRoute::Updates),
            LaunchTarget::Search(q) => {
                self.search_entry.set_text(&q);
                self.navigate(NavRoute::Search(q));
            }
            LaunchTarget::Details(id) => self.open_app_detail(&id),
            LaunchTarget::InstallFile(path) => self.prompt_install_local_file(&path),
        }
    }

    fn prompt_install_local_file(self: &Rc<Self>, path_str: &str) {
        if path_str.ends_with(".flatpak") {
            let dlg = adw::AlertDialog::new(
                Some("ローカルバンドルの宣言的導入について"),
                Some(&format!(
                    "「{path_str}」は単体 `.flatpak` バンドルファイルです。\n\nRingo ソフトウェアは NixOS の宣言的管理（/etc/nixos/flatpak-apps.json）でアプリを導入するため、Flathub / リポジトリ経由または `.flatpakref` をご利用ください。\nバンドルを固定導入する場合は `/etc/nixos/modules/flatpak.nix` の `bundle` 宣言に追加してください。"
                )),
            );
            dlg.add_response("ok", "閉じる");
            dlg.set_default_response(Some("ok"));
            dlg.present(Some(&self.window));
            return;
        }

        if path_str.starts_with("flatpak+https://")
            || path_str.starts_with("https://")
            || path_str.starts_with("http://")
        {
            self.show_toast("flatpakref 情報を取得中…");
            let uri = path_str.to_string();
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(flatpak::fetch_flatpakref_url(&uri));
            });
            let ctrl_c = Rc::clone(self);
            let uri_fallback = path_str.to_string();
            glib::timeout_add_local(Duration::from_millis(60), move || match rx.try_recv() {
                Ok(Some(info)) => {
                    ctrl_c.present_flatpakref_confirm(info);
                    glib::ControlFlow::Break
                }
                Ok(None) | Err(mpsc::TryRecvError::Disconnected) => {
                    app_common::show_error_dialog(
                        Some(&ctrl_c.window),
                        "flatpakref を読み込めませんでした",
                        &format!("URL からアプリ情報を取得できませんでした:\n{uri_fallback}"),
                    );
                    glib::ControlFlow::Break
                }
                Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            });
            return;
        }

        let p = Path::new(path_str);
        if let Some(info) = flatpak::parse_flatpakref(p) {
            self.present_flatpakref_confirm(info);
        } else {
            app_common::show_error_dialog(
                Some(&self.window),
                "サポートされていないファイルです",
                &format!(
                    "宣言的インストールとして解析できませんでした:\n{path_str}\n\n`.flatpakref` または Flathub カタログからインストールしてください。"
                ),
            );
        }
    }

    fn present_flatpakref_confirm(self: &Rc<Self>, info: flatpak::FlatpakRefInfo) {
        let is_flathub_url = info.url.contains("flathub.org");
        let origin = if is_flathub_url {
            "flathub".to_string()
        } else {
            info.suggest_remote_name
                .clone()
                .filter(|s| declarative::is_valid_remote_name(s))
                .unwrap_or_else(|| "flathub".to_string())
        };
        let add_remote_url = if origin != "flathub" {
            info.runtime_repo
                .clone()
                .filter(|u| declarative::is_valid_remote_url(u))
        } else {
            None
        };
        let repo_desc = if let Some(ref rurl) = add_remote_url {
            format!("{origin} ({rurl})")
        } else if !info.url.is_empty() {
            format!("{origin} ({})", info.url)
        } else {
            origin.clone()
        };
        let title = format!("「{}」を宣言的にインストールしますか？", info.title);
        let body = format!(
            "アプリ ID: {}\nリモート: {repo_desc}\n\n/etc/nixos/flatpak-apps.json へ追記し、nixos-rebuild switch で反映します。",
            info.app_id
        );

        let dlg = adw::AlertDialog::new(Some(&title), Some(&body));
        dlg.add_response("cancel", "キャンセル");
        dlg.add_response("install", "宣言的にインストール");
        dlg.set_response_appearance("install", adw::ResponseAppearance::Suggested);
        dlg.set_default_response(Some("install"));

        let ctrl_c = Rc::clone(self);
        dlg.connect_response(None, move |_, resp| {
            if resp == "install" {
                let scope = ctrl_c.prefs.borrow().default_scope;
                let op = DeclarativeOp::InstallApp {
                    app_id: info.app_id.clone(),
                    origin: origin.clone(),
                    scope,
                    add_remote_url: add_remote_url.clone(),
                };
                let app_id = info.app_id.clone();
                let app_name = info.title.clone();
                ctrl_c.prompt_sudo_and_run(
                    &format!("「{app_name}」を NixOS に宣言追加して反映します"),
                    move |c, pw| {
                        c.start_declarative_task(
                            Some(app_id.clone()),
                            app_name.clone(),
                            TaskKind::Install,
                            op.clone(),
                            pw,
                        );
                    },
                );
            }
        });
        dlg.present(Some(&self.window));
    }

    pub fn update_sidebar_badges(&self) {
        let snap = self.catalog.borrow();
        let inst_n = snap.installed.len();
        if inst_n > 0 {
            self.installed_badge.set_label(&inst_n.to_string());
            self.installed_badge.set_visible(true);
        } else {
            self.installed_badge.set_visible(false);
        }

        let upd_n = snap.pending_app_updates().len() + snap.firmware_updates.len();
        if upd_n > 0 {
            self.updates_badge.set_label(&upd_n.to_string());
            self.updates_badge.set_visible(true);
        } else {
            self.updates_badge.set_visible(false);
        }
    }

    pub fn reload_state_async(self: &Rc<Self>, include_online_feeds: bool) {
        // Stage 1: Fast local AppStream + installed apps + cached collections
        let (tx1, rx1) = mpsc::channel();
        std::thread::spawn(move || {
            let apps = appstream::load_all_appstream_apps();
            let by_id = appstream::build_id_index(&apps);
            let installed = flatpak::list_installed();
            let remotes = flatpak::list_remotes();
            let collections = flathub::load_cached_collections();
            let declared_state = declarative::load_declared_state(&declarative::nixos_dir());
            let _ = tx1.send(CatalogSnapshot {
                apps,
                by_id,
                installed,
                updates: Vec::new(),
                firmware_updates: Vec::new(),
                remotes,
                collections,
                nixos_declared: declared_state.declared_ids,
                declared_sources: declared_state.sources,
                builtin_remotes: declared_state.builtin_remotes,
                manifest_counts: declared_state.manifest_counts,
            });
        });

        let ctrl_c = Rc::clone(self);
        glib::timeout_add_local(Duration::from_millis(40), move || match rx1.try_recv() {
            Ok(mut snap) => {
                // Preserve previously known updates during quick refresh until stage 2 finishes
                let prev_updates = ctrl_c.catalog.borrow().updates.clone();
                let prev_fw = ctrl_c.catalog.borrow().firmware_updates.clone();
                snap.updates = prev_updates;
                snap.firmware_updates = prev_fw;

                let need_online = include_online_feeds
                    && ctrl_c.prefs.borrow().online_collections
                    && !flathub::is_collections_fresh(&snap.collections);

                *ctrl_c.catalog.borrow_mut() = snap;
                ctrl_c.loading_initial.set(false);
                ctrl_c.update_sidebar_badges();
                ctrl_c.refresh_current_view();

                if let Some(target) = ctrl_c.pending_target.borrow_mut().take() {
                    ctrl_c.handle_launch_target(target);
                }

                // Stage 2: Background update check + Flathub online collection sync
                ctrl_c.run_background_sync(need_online);
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
        });
    }

    fn run_background_sync(self: &Rc<Self>, fetch_online: bool) {
        let (tx, rx) = mpsc::channel::<(Vec<UpdateItem>, Vec<FirmwareUpdate>, Option<FlathubCollections>)>();
        std::thread::spawn(move || {
            let updates = flatpak::list_updates();
            let fw = flatpak::check_firmware_updates();
            let cols = if fetch_online {
                flathub::fetch_flathub_collections()
            } else {
                None
            };
            let _ = tx.send((updates, fw, cols));
        });

        let ctrl_c = Rc::clone(self);
        glib::timeout_add_local(Duration::from_millis(120), move || match rx.try_recv() {
            Ok((updates, fw, cols)) => {
                let mut changed_discover = false;
                {
                    let mut snap = ctrl_c.catalog.borrow_mut();
                    snap.updates = updates;
                    snap.firmware_updates = fw;
                    if let Some(c) = cols {
                        snap.collections = c;
                        changed_discover = true;
                    }
                }
                ctrl_c.update_sidebar_badges();
                let route = ctrl_c.route.borrow().clone();
                if matches!(route, NavRoute::Updates)
                    || (changed_discover && matches!(route, NavRoute::Discover))
                {
                    ctrl_c.refresh_current_view();
                }
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
        });
    }

    pub fn is_app_busy(&self, app_id: &str) -> bool {
        self.active_task
            .borrow()
            .as_ref()
            .is_some_and(|t| t.app_id.as_deref() == Some(app_id) || matches!(t.kind, TaskKind::UpdateAll))
    }

    pub fn active_task_for(&self, app_id: &str) -> Option<ActiveTask> {
        self.active_task
            .borrow()
            .as_ref()
            .filter(|t| t.app_id.as_deref() == Some(app_id))
            .cloned()
    }

    pub fn launch_app(&self, app_id: &str, scope: InstallScope) {
        if let Err(e) = flatpak::launch_app(app_id, scope) {
            app_common::show_error_dialog(Some(&self.window), "起動エラー", &e);
        }
    }

    pub fn copy_to_clipboard(&self, text: &str, toast_msg: &str) {
        if let Some(disp) = gtk::gdk::Display::default() {
            disp.clipboard().set_text(text);
            self.show_toast(toast_msg);
        }
    }

    pub fn show_toast(&self, msg: &str) {
        let toast = adw::Toast::new(msg);
        toast.set_timeout(3);
        self.toast_overlay.add_toast(toast);
    }

    pub fn prompt_sudo_and_run<F>(self: &Rc<Self>, reason: &str, on_auth: F)
    where
        F: Fn(Rc<StoreController>, Option<SecretPassword>) + 'static,
    {
        if self.active_task.borrow().is_some() {
            self.show_toast("別のインストール・更新処理が実行中です");
            return;
        }
        if declarative::check_sudo_nopasswd() {
            on_auth(Rc::clone(self), None);
            return;
        }

        let dlg = adw::Dialog::builder()
            .title("管理者認証が必要です")
            .content_width(420)
            .build();

        let tv = adw::ToolbarView::new();
        tv.add_top_bar(&adw::HeaderBar::new());

        let outer = app_common::make_box(true, 12, "");
        outer.set_margin_start(20);
        outer.set_margin_end(20);
        outer.set_margin_top(12);
        outer.set_margin_bottom(20);

        let desc = app_common::make_label(
            &format!("{reason}\n\n続けるには sudo パスワードを入力してください。"),
            "app-store-page-subtitle",
            true,
            false,
            false,
        );
        outer.append(&desc);

        let pw_entry = gtk::PasswordEntry::new();
        pw_entry.set_show_peek_icon(true);
        pw_entry.set_placeholder_text(Some("パスワード"));
        outer.append(&pw_entry);

        let err_label = gtk::Label::new(None);
        err_label.set_wrap(true);
        err_label.set_xalign(0.0);
        err_label.add_css_class("error");
        err_label.set_visible(false);
        outer.append(&err_label);

        let btn_row = app_common::make_box(false, 8, "");
        btn_row.set_halign(gtk::Align::End);
        btn_row.set_margin_top(4);

        let cancel_btn = gtk::Button::with_label("キャンセル");
        let ok_btn = gtk::Button::with_label("認証して反映");
        ok_btn.add_css_class("app-store-cta-primary");
        btn_row.append(&cancel_btn);
        btn_row.append(&ok_btn);
        outer.append(&btn_row);

        tv.set_content(Some(&outer));
        dlg.set_child(Some(&tv));

        let dlg_cancel = dlg.clone();
        cancel_btn.connect_clicked(move |_| {
            dlg_cancel.close();
        });

        let on_auth_rc = Rc::new(on_auth);
        let verifying = Rc::new(Cell::new(false));
        let submit = {
            let ctrl_c = Rc::clone(self);
            let dlg_c = dlg.clone();
            let pw_c = pw_entry.clone();
            let err_c = err_label.clone();
            let ok_c = ok_btn.clone();
            let can_c = cancel_btn.clone();
            let ver_c = Rc::clone(&verifying);
            let cb_c = Rc::clone(&on_auth_rc);
            Rc::new(move || {
                if ver_c.get() {
                    return;
                }
                let raw = pw_c.text().to_string();
                if raw.is_empty() {
                    err_c.set_label("パスワードを入力してください。");
                    err_c.set_visible(true);
                    pw_c.grab_focus();
                    return;
                }
                ver_c.set(true);
                ok_c.set_sensitive(false);
                can_c.set_sensitive(false);
                pw_c.set_sensitive(false);
                err_c.set_visible(false);

                let (tx, rx) = mpsc::channel::<Result<SecretPassword, String>>();
                std::thread::spawn(move || {
                    let secret = SecretPassword::new(raw);
                    let res = declarative::verify_sudo_password(secret.as_str()).map(|()| secret);
                    let _ = tx.send(res);
                });

                let ctrl_cb = Rc::clone(&ctrl_c);
                let dlg_cb = dlg_c.clone();
                let pw_cb = pw_c.clone();
                let err_cb = err_c.clone();
                let ok_cb = ok_c.clone();
                let can_cb = can_c.clone();
                let ver_cb = Rc::clone(&ver_c);
                let cb_cb = Rc::clone(&cb_c);

                glib::timeout_add_local(Duration::from_millis(30), move || match rx.try_recv() {
                    Ok(Ok(secret)) => {
                        ver_cb.set(false);
                        dlg_cb.close();
                        cb_cb(Rc::clone(&ctrl_cb), Some(secret));
                        glib::ControlFlow::Break
                    }
                    Ok(Err(msg)) => {
                        ver_cb.set(false);
                        ok_cb.set_sensitive(true);
                        can_cb.set_sensitive(true);
                        pw_cb.set_sensitive(true);
                        pw_cb.set_text("");
                        err_cb.set_label(&msg);
                        err_cb.set_visible(true);
                        pw_cb.grab_focus();
                        glib::ControlFlow::Break
                    }
                    Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        ver_cb.set(false);
                        ok_cb.set_sensitive(true);
                        can_cb.set_sensitive(true);
                        pw_cb.set_sensitive(true);
                        glib::ControlFlow::Break
                    }
                });
            })
        };

        let submit_btn = Rc::clone(&submit);
        ok_btn.connect_clicked(move |_| submit_btn());
        let submit_enter = Rc::clone(&submit);
        pw_entry.connect_activate(move |_| submit_enter());

        dlg.present(Some(&self.window));
        pw_entry.grab_focus();
    }

    pub fn start_install(
        self: &Rc<Self>,
        app_id: String,
        app_name: String,
        remote: String,
        scope: InstallScope,
    ) {
        let origin = if remote.trim().is_empty() {
            "flathub".to_string()
        } else {
            remote
        };
        let reason = format!(
            "「{app_name}」を /etc/nixos/flatpak-apps.json（{}）へ宣言追加し、nixos-rebuild switch でインストールします。",
            scope.label_ja()
        );
        self.prompt_sudo_and_run(&reason, move |c, pw| {
            let op = DeclarativeOp::InstallApp {
                app_id: app_id.clone(),
                origin: origin.clone(),
                scope,
                add_remote_url: None,
            };
            c.start_declarative_task(Some(app_id.clone()), app_name.clone(), TaskKind::Install, op, pw);
        });
    }

    pub fn start_update(self: &Rc<Self>, app_id: String, app_name: String, scope: InstallScope) {
        let args = flatpak::build_update_args(&app_id, scope);
        if scope == InstallScope::System {
            let reason = format!("システムスコープの「{app_name}」をアップデートします。");
            self.prompt_sudo_and_run(&reason, move |c, pw| {
                c.run_privileged_flatpak_task(
                    Some(app_id.clone()),
                    app_name.clone(),
                    TaskKind::Update,
                    args.clone(),
                    pw,
                );
            });
        } else {
            self.run_task(Some(app_id), app_name, TaskKind::Update, args);
        }
    }

    pub fn start_update_all(self: &Rc<Self>) {
        let (has_user, has_sys) = {
            let snap = self.catalog.borrow();
            let u = snap.updates.iter().any(|x| x.scope == InstallScope::User);
            let s = snap.updates.iter().any(|x| x.scope == InstallScope::System);
            (u, s)
        };
        let (do_user, do_sys) = if !has_user && !has_sys {
            let def = self.prefs.borrow().default_scope;
            (def == InstallScope::User, def == InstallScope::System)
        } else {
            (has_user, has_sys)
        };

        if do_sys {
            self.prompt_sudo_and_run("すべての Flatpak アプリ・ランタイムをアップデートします。", move |c, pw| {
                c.run_update_all_scopes(do_user, do_sys, pw);
            });
        } else {
            self.run_update_all_scopes(do_user, false, None);
        }
    }

    fn run_update_all_scopes(
        self: &Rc<Self>,
        do_user: bool,
        do_sys: bool,
        password: Option<SecretPassword>,
    ) {
        if self.active_task.borrow().is_some() {
            self.show_toast("別のインストール・更新処理が実行中です");
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        *self.cancel_flag.borrow_mut() = Some(Arc::clone(&cancel));
        *self.active_task.borrow_mut() = Some(ActiveTask {
            app_id: None,
            title: "すべてのアプリ".to_string(),
            kind: TaskKind::UpdateAll,
            fraction: 0.05,
            status_text: "一括更新中".to_string(),
        });
        self.task_label.set_label("すべてのアプリ — 一括更新中…");
        self.task_pill.set_visible(true);
        self.refresh_current_view();

        let (tx, rx) = mpsc::channel::<TaskMsg>();
        let cancel_bg = Arc::clone(&cancel);
        std::thread::spawn(move || {
            let res = (|| -> Result<(), String> {
                if do_user {
                    let args = flatpak::build_update_all_args(InstallScope::User);
                    let tx_u = tx.clone();
                    flatpak::run_flatpak_streamed(&args, &cancel_bg, |frac, status| {
                        let scaled = if do_sys { frac * 0.6 } else { frac };
                        let _ = tx_u.send(TaskMsg::Progress(scaled, format!("ユーザー: {status}")));
                    })?;
                }
                if do_sys {
                    let args = flatpak::build_update_all_args(InstallScope::System);
                    let tx_s = tx.clone();
                    declarative::run_flatpak_streamed_privileged(
                        &args,
                        password.as_ref(),
                        &cancel_bg,
                        |frac, status| {
                            let scaled = if do_user { 0.6 + frac * 0.4 } else { frac };
                            let _ = tx_s.send(TaskMsg::Progress(scaled, format!("システム: {status}")));
                        },
                    )?;
                }
                Ok(())
            })();
            let _ = tx.send(TaskMsg::Done(res));
        });

        self.poll_task_channel(rx, None, "すべてのアプリ".to_string(), TaskKind::UpdateAll);
    }

    pub fn confirm_and_uninstall(
        self: &Rc<Self>,
        app_id: String,
        app_name: String,
        scope: InstallScope,
    ) {
        let source = self.catalog.borrow().declared_sources.get(&app_id).copied();
        let body = match source {
            Some(declarative::DeclaredSource::Profile) => format!(
                "「{app_name}」をアンインストールしますか？\n\n/etc/nixos/flatpak-apps.json の除外リストへ追加し、nixos-rebuild switch で宣言的に削除します（元の modules/flatpak.nix は変更しません）。"
            ),
            Some(declarative::DeclaredSource::StoreManifest) => format!(
                "「{app_name}」をアンインストールしますか？\n\n/etc/nixos/flatpak-apps.json から削除し、nixos-rebuild switch で宣言的にアンインストールします。"
            ),
            None => format!(
                "「{app_name}」をアンインストールしますか？\n\n/etc/nixos/flatpak-apps.json を更新し、nixos-rebuild switch で宣言的に同期・削除します。"
            ),
        };

        let dlg = adw::AlertDialog::new(Some("アプリをアンインストール"), Some(&body));
        dlg.add_response("cancel", "キャンセル");
        dlg.add_response("remove", "宣言的にアンインストール");
        dlg.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
        dlg.set_default_response(Some("cancel"));

        let ctrl_c = Rc::clone(self);
        dlg.connect_response(None, move |_, resp| {
            if resp == "remove" {
                let id_c = app_id.clone();
                let name_c = app_name.clone();
                let reason = format!(
                    "「{name_c}」を /etc/nixos/flatpak-apps.json から除外・削除し、nixos-rebuild switch でアンインストールします。"
                );
                ctrl_c.prompt_sudo_and_run(&reason, move |c, pw| {
                    let op = DeclarativeOp::UninstallApp {
                        app_id: id_c.clone(),
                        scope,
                    };
                    c.start_declarative_task(
                        Some(id_c.clone()),
                        name_c.clone(),
                        TaskKind::Uninstall,
                        op,
                        pw,
                    );
                });
            }
        });
        dlg.present(Some(&self.window));
    }

    pub fn start_add_remote(
        self: &Rc<Self>,
        name: String,
        url: String,
        scope: InstallScope,
    ) {
        let reason = format!(
            "Flatpak リモート「{name}」({}) を /etc/nixos/flatpak-apps.json へ宣言追加し、nixos-rebuild switch で反映します。",
            scope.label_ja()
        );
        self.prompt_sudo_and_run(&reason, move |c, pw| {
            let op = DeclarativeOp::AddRemote {
                name: name.clone(),
                url: url.clone(),
                scope,
            };
            c.start_declarative_task(None, format!("リモート {name}"), TaskKind::AddRemote, op, pw);
        });
    }

    pub fn start_remove_remote(self: &Rc<Self>, name: String, scope: InstallScope) {
        let reason = format!(
            "Flatpak リモート「{name}」({}) を /etc/nixos/flatpak-apps.json から削除し、nixos-rebuild switch で反映します。",
            scope.label_ja()
        );
        self.prompt_sudo_and_run(&reason, move |c, pw| {
            let op = DeclarativeOp::RemoveRemote {
                name: name.clone(),
                scope,
            };
            c.start_declarative_task(
                None,
                format!("リモート {name}"),
                TaskKind::RemoveRemote,
                op,
                pw,
            );
        });
    }

    pub fn refresh_catalog_from_network(self: &Rc<Self>) {
        let scope = self.prefs.borrow().default_scope;
        let args = flatpak::build_refresh_appstream_args(scope);
        self.run_task(None, "カタログ".to_string(), TaskKind::RefreshCatalog, args);
    }

    pub fn cancel_active_task(&self) {
        if let Some(ref flag) = *self.cancel_flag.borrow() {
            flag.store(true, Ordering::Relaxed);
            self.show_toast("キャンセルを要求しました…");
        }
    }

    fn start_declarative_task(
        self: &Rc<Self>,
        app_id: Option<String>,
        title: String,
        kind: TaskKind,
        op: DeclarativeOp,
        password: Option<SecretPassword>,
    ) {
        if self.active_task.borrow().is_some() {
            self.show_toast("別のインストール・更新処理が実行中です");
            return;
        }
        let verb = match kind {
            TaskKind::Install => "宣言的インストール中",
            TaskKind::Uninstall => "宣言的削除中",
            TaskKind::AddRemote => "リモート宣言追加中",
            TaskKind::RemoveRemote => "リモート宣言削除中",
            _ => "宣言的反映中",
        };
        let cancel = Arc::new(AtomicBool::new(false));
        *self.cancel_flag.borrow_mut() = Some(Arc::clone(&cancel));
        *self.active_task.borrow_mut() = Some(ActiveTask {
            app_id: app_id.clone(),
            title: title.clone(),
            kind: kind.clone(),
            fraction: 0.05,
            status_text: verb.to_string(),
        });
        self.task_label.set_label(&format!("{title} — {verb}…"));
        self.task_pill.set_visible(true);
        self.refresh_current_view();

        let (tx, rx) = mpsc::channel::<TaskMsg>();
        let cancel_bg = Arc::clone(&cancel);
        std::thread::spawn(move || {
            let tx_p = tx.clone();
            let res = declarative::run_declarative_op(op, password.as_ref(), &cancel_bg, move |frac, status| {
                let _ = tx_p.send(TaskMsg::Progress(frac, status));
            });
            let _ = tx.send(TaskMsg::Done(res));
        });

        self.poll_task_channel(rx, app_id, title, kind);
    }

    fn run_privileged_flatpak_task(
        self: &Rc<Self>,
        app_id: Option<String>,
        title: String,
        kind: TaskKind,
        args: Vec<String>,
        password: Option<SecretPassword>,
    ) {
        if self.active_task.borrow().is_some() {
            self.show_toast("別のインストール・更新処理が実行中です");
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        *self.cancel_flag.borrow_mut() = Some(Arc::clone(&cancel));
        *self.active_task.borrow_mut() = Some(ActiveTask {
            app_id: app_id.clone(),
            title: title.clone(),
            kind: kind.clone(),
            fraction: 0.05,
            status_text: "更新中".to_string(),
        });
        self.task_label.set_label(&format!("{title} — 更新中…"));
        self.task_pill.set_visible(true);
        self.refresh_current_view();

        let (tx, rx) = mpsc::channel::<TaskMsg>();
        let cancel_bg = Arc::clone(&cancel);
        std::thread::spawn(move || {
            let res = declarative::run_flatpak_streamed_privileged(
                &args,
                password.as_ref(),
                &cancel_bg,
                |frac, status| {
                    let _ = tx.send(TaskMsg::Progress(frac, status));
                },
            );
            let _ = tx.send(TaskMsg::Done(res));
        });

        self.poll_task_channel(rx, app_id, title, kind);
    }

    fn run_task(
        self: &Rc<Self>,
        app_id: Option<String>,
        title: String,
        kind: TaskKind,
        args: Vec<String>,
    ) {
        if self.active_task.borrow().is_some() {
            self.show_toast("別のインストール・更新処理が実行中です");
            return;
        }

        let verb = match kind {
            TaskKind::Install => "インストール中",
            TaskKind::Update => "更新中",
            TaskKind::Uninstall => "削除中",
            TaskKind::UpdateAll => "一括更新中",
            TaskKind::RefreshCatalog => "カタログ同期中",
            TaskKind::AddRemote => "リモート追加中",
            TaskKind::RemoveRemote => "リモート削除中",
        };

        let cancel = Arc::new(AtomicBool::new(false));
        *self.cancel_flag.borrow_mut() = Some(Arc::clone(&cancel));
        *self.active_task.borrow_mut() = Some(ActiveTask {
            app_id: app_id.clone(),
            title: title.clone(),
            kind: kind.clone(),
            fraction: 0.05,
            status_text: verb.to_string(),
        });
        self.task_label.set_label(&format!("{title} — {verb}…"));
        self.task_pill.set_visible(true);
        self.refresh_current_view();

        let (tx, rx) = mpsc::channel::<TaskMsg>();
        let cancel_bg = Arc::clone(&cancel);
        std::thread::spawn(move || {
            let res = flatpak::run_flatpak_streamed(&args, &cancel_bg, |frac, status| {
                let _ = tx.send(TaskMsg::Progress(frac, status));
            });
            let _ = tx.send(TaskMsg::Done(res));
        });

        self.poll_task_channel(rx, app_id, title, kind);
    }

    fn poll_task_channel(
        self: &Rc<Self>,
        rx: mpsc::Receiver<TaskMsg>,
        app_id: Option<String>,
        title: String,
        kind: TaskKind,
    ) {
        let ctrl_c = Rc::clone(self);
        let mut last_detail_tick = std::time::Instant::now();
        glib::timeout_add_local(Duration::from_millis(80), move || {
            let mut finished: Option<Result<(), String>> = None;
            let mut latest_prog: Option<(f64, String)> = None;

            while let Ok(msg) = rx.try_recv() {
                match msg {
                    TaskMsg::Progress(f, s) => latest_prog = Some((f, s)),
                    TaskMsg::Done(r) => {
                        finished = Some(r);
                        break;
                    }
                }
            }

            if let Some((frac, status)) = latest_prog {
                if let Some(ref mut task) = *ctrl_c.active_task.borrow_mut() {
                    task.fraction = frac;
                    task.status_text = status.clone();
                    ctrl_c.task_label.set_label(&format!(
                        "{} — {} ({:.0}%)",
                        task.title,
                        status,
                        frac * 100.0
                    ));
                }
                if last_detail_tick.elapsed() >= Duration::from_millis(350) {
                    last_detail_tick = std::time::Instant::now();
                    if let Some(ref open_id) = ctrl_c.active_detail_id.borrow().clone() {
                        if app_id.as_deref() == Some(open_id.as_str()) {
                            ctrl_c.rebuild_open_detail(open_id);
                        }
                    }
                }
            }

            if let Some(result) = finished {
                *ctrl_c.active_task.borrow_mut() = None;
                *ctrl_c.cancel_flag.borrow_mut() = None;
                ctrl_c.task_pill.set_visible(false);

                match result {
                    Ok(()) => {
                        let done_msg = match kind {
                            TaskKind::Install => {
                                format!("「{title}」を宣言的にインストールしました")
                            }
                            TaskKind::Update => format!("「{title}」をアップデートしました"),
                            TaskKind::Uninstall => {
                                format!("「{title}」を宣言的にアンインストールしました")
                            }
                            TaskKind::UpdateAll => "すべてのアップデートが完了しました".to_string(),
                            TaskKind::RefreshCatalog => {
                                "カタログを最新の状態に更新しました".to_string()
                            }
                            TaskKind::AddRemote => {
                                format!("「{title}」を宣言的に追加しました")
                            }
                            TaskKind::RemoveRemote => {
                                format!("「{title}」を宣言的に削除しました")
                            }
                        };
                        ctrl_c.show_toast(&done_msg);
                    }
                    Err(err) => {
                        app_common::show_error_dialog(
                            Some(&ctrl_c.window),
                            &format!("{title} の操作に失敗しました"),
                            &err,
                        );
                    }
                }
                ctrl_c.reload_state_async(matches!(
                    kind,
                    TaskKind::RefreshCatalog | TaskKind::AddRemote
                ));
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    }
}

enum TaskMsg {
    Progress(f64, String),
    Done(Result<(), String>),
}

fn current_user_display_name() -> String {
    let real = glib::real_name();
    let real_s = real.to_string_lossy();
    if !real_s.is_empty() && real_s != "Unknown" {
        return real_s.into_owned();
    }
    glib::user_name().to_string_lossy().into_owned()
}

fn load_user_avatar() -> Option<gtk::gdk::Texture> {
    let user = glib::user_name().to_string_lossy().into_owned();
    let candidates = [
        glib::home_dir().join(".face"),
        std::path::PathBuf::from(format!("/var/lib/AccountsService/icons/{user}")),
    ];
    for p in candidates {
        if p.is_file() {
            if let Ok(tex) = gtk::gdk::Texture::from_filename(&p) {
                return Some(tex);
            }
        }
    }
    None
}
