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
        split_view.set_min_sidebar_width(226.0);
        split_view.set_max_sidebar_width(256.0);
        split_view.set_sidebar_width_fraction(0.21);
        bp.add_setter(&split_view, "collapsed", Some(&true.to_value()));
        window.add_breakpoint(bp);

        // ------------------------------------------------------------ Sidebar
        let sidebar_tv = adw::ToolbarView::new();
        sidebar_tv.add_css_class("app-store-sidebar");

        let sb_header = adw::HeaderBar::new();
        sb_header.set_show_title(false);
        sb_header.set_show_end_title_buttons(false);
        sidebar_tv.add_top_bar(&sb_header);

        let sb_body = app_common::make_box(true, 0, "");

        let search_entry = gtk::SearchEntry::new();
        search_entry.set_placeholder_text(Some("検索"));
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
        let sep = gtk::Separator::new(gtk::Orientation::Horizontal);
        sep.add_css_class("app-store-nav-sep");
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
        acc_text.append(&app_common::make_label(
            &user_name,
            "app-store-nav-label",
            false,
            false,
            true,
        ));
        acc_text.append(&app_common::make_label(
            "Ringo App Store",
            "app-store-lockup-sub",
            false,
            false,
            true,
        ));
        acc_box.append(&acc_text);
        account_btn.set_child(Some(&acc_box));
        sidebar_tv.add_bottom_bar(&account_btn);

        sidebar_tv.set_content(Some(&sb_body));
        split_view.set_sidebar(Some(&sidebar_tv));

        // ------------------------------------------------------------ Main Content
        let nav_view = adw::NavigationView::new();
        let root_tv = adw::ToolbarView::new();

        let content_header = adw::HeaderBar::new();
        content_header.set_show_title(false);
        content_header.set_show_start_title_buttons(false);
        content_header.add_css_class("app-store-content-header");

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
        let acc_menu_box = app_common::make_box(true, 4, "");
        acc_menu_box.set_margin_start(6);
        acc_menu_box.set_margin_end(6);
        acc_menu_box.set_margin_top(6);
        acc_menu_box.set_margin_bottom(6);

        let add_menu_btn = |label: &str, cb: Box<dyn Fn()>| {
            let b = gtk::Button::with_label(label);
            b.add_css_class("flat");
            b.set_halign(gtk::Align::Fill);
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
        hb.add_css_class("app-store-content-header");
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
        let p = Path::new(path_str);
        let (title, body) = if let Some(info) = flatpak::parse_flatpakref(p) {
            (
                format!("「{}」をインストールしますか？", info.title),
                format!("アプリ ID: {}\nリポジトリ: {}", info.app_id, info.url),
            )
        } else {
            (
                "Flatpak パッケージをインストールしますか？".to_string(),
                format!("ファイル: {path_str}"),
            )
        };

        let dlg = adw::AlertDialog::new(Some(&title), Some(&body));
        dlg.add_response("cancel", "キャンセル");
        dlg.add_response("install", "インストール");
        dlg.set_response_appearance("install", adw::ResponseAppearance::Suggested);
        dlg.set_default_response(Some("install"));

        let path_owned = path_str.to_string();
        let ctrl_c = Rc::clone(self);
        dlg.connect_response(None, move |_, resp| {
            if resp == "install" {
                let scope = ctrl_c.prefs.borrow().default_scope;
                let args = flatpak::build_install_file_args(&path_owned, scope);
                ctrl_c.run_task(None, "ローカルパッケージ".to_string(), TaskKind::Install, args);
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
            let nixos_declared = flatpak::detect_nixos_declared_apps();
            let _ = tx1.send(CatalogSnapshot {
                apps,
                by_id,
                installed,
                updates: Vec::new(),
                firmware_updates: Vec::new(),
                remotes,
                collections,
                nixos_declared,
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

    pub fn start_install(
        self: &Rc<Self>,
        app_id: String,
        app_name: String,
        remote: String,
        scope: InstallScope,
    ) {
        let args = flatpak::build_install_args(&app_id, &remote, scope);
        self.run_task(Some(app_id), app_name, TaskKind::Install, args);
    }

    pub fn start_update(self: &Rc<Self>, app_id: String, app_name: String, scope: InstallScope) {
        let args = flatpak::build_update_args(&app_id, scope);
        self.run_task(Some(app_id), app_name, TaskKind::Update, args);
    }

    pub fn start_update_all(self: &Rc<Self>) {
        let scope = self.prefs.borrow().default_scope;
        let args = flatpak::build_update_all_args(scope);
        self.run_task(None, "すべてのアプリ".to_string(), TaskKind::UpdateAll, args);
    }

    pub fn confirm_and_uninstall(
        self: &Rc<Self>,
        app_id: String,
        app_name: String,
        scope: InstallScope,
    ) {
        let is_nix = self.catalog.borrow().nixos_declared.contains(&app_id);
        let body = if is_nix {
            format!(
                "「{app_name}」をアンインストールしますか？\n\n※ このアプリは /etc/nixos/modules/flatpak.nix で宣言されています。次回の nixos-rebuild 時に再同期される場合があります。"
            )
        } else {
            format!("「{app_name}」をこのコンピュータから削除しますか？")
        };

        let dlg = adw::AlertDialog::new(Some("アプリをアンインストール"), Some(&body));
        dlg.add_response("cancel", "キャンセル");
        dlg.add_response("remove", "アンインストール");
        dlg.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
        dlg.set_default_response(Some("cancel"));

        let ctrl_c = Rc::clone(self);
        dlg.connect_response(None, move |_, resp| {
            if resp == "remove" {
                let args = flatpak::build_uninstall_args(&app_id, scope);
                ctrl_c.run_task(Some(app_id.clone()), app_name.clone(), TaskKind::Uninstall, args);
            }
        });
        dlg.present(Some(&self.window));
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

        enum Msg {
            Progress(f64, String),
            Done(Result<(), String>),
        }

        let (tx, rx) = mpsc::channel::<Msg>();
        let cancel_bg = Arc::clone(&cancel);
        std::thread::spawn(move || {
            let res = flatpak::run_flatpak_streamed(&args, &cancel_bg, |frac, status| {
                let _ = tx.send(Msg::Progress(frac, status));
            });
            let _ = tx.send(Msg::Done(res));
        });

        let ctrl_c = Rc::clone(self);
        let mut last_detail_tick = std::time::Instant::now();
        glib::timeout_add_local(Duration::from_millis(80), move || {
            let mut finished: Option<Result<(), String>> = None;
            let mut latest_prog: Option<(f64, String)> = None;

            while let Ok(msg) = rx.try_recv() {
                match msg {
                    Msg::Progress(f, s) => latest_prog = Some((f, s)),
                    Msg::Done(r) => {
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
                            TaskKind::Install => format!("「{title}」をインストールしました"),
                            TaskKind::Update => format!("「{title}」をアップデートしました"),
                            TaskKind::Uninstall => format!("「{title}」をアンインストールしました"),
                            TaskKind::UpdateAll => "すべてのアップデートが完了しました".to_string(),
                            TaskKind::RefreshCatalog => "カタログを最新の状態に更新しました".to_string(),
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
                ctrl_c.reload_state_async(matches!(kind, TaskKind::RefreshCatalog));
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    }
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
