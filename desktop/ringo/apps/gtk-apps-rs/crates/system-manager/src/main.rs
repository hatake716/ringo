//! System Manager GTK4/libadwaita single-window application (`app.py` + `manager.py` parity).

mod cloud_storage;
mod dashboard;
mod fan_backend;
mod fan_card;
mod fan_core;
mod fan_dialogs;
mod fan_hw;
mod fan_ui;
mod fan_widgets;
mod htop_core;
mod htop_view;
mod htop_widgets;
mod metrics;
mod net_core;
mod net_panel;
mod proc_util;
mod quota;
mod scale;
mod sha256;
mod speedtest;
mod style;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::Path;
use std::process::{Command, ExitCode};
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use app_common::rsvg::texture_from_svg_bytes;
use app_common::{make_box, make_label};
use serde_json::{json, Map};

use crate::dashboard::{ActivityPage, QuotasPage};
use crate::fan_backend::{Client, SOCKET_PATH};
use crate::fan_core::{hardware_snapshot, ProfileStore, StartupProfile};
use crate::fan_ui::FanControls;
use crate::net_panel::{NetworkPanel, APP_ID};
use crate::scale::{compute_scale, LayoutState, MIN_WINDOW_H, MIN_WINDOW_W};
use crate::style::{apply_scale, install_styles, ICON_SVG};

const SECTIONS: &[(&str, &[(&str, &str, &str)])] = &[
    (
        "システム",
        &[
            ("activity", "utilities-system-monitor-symbolic", "アクティビティ"),
            ("fan", "preferences-system-symbolic", "ファンコントロール"),
            ("quotas", "view-list-symbolic", "AI サービスの利用枠"),
        ],
    ),
    (
        "通信セキュリティ",
        &[
            ("overview", "network-wired-symbolic", "通信の状況"),
            ("send", "go-up-symbolic", "送信の詳細"),
            ("receive", "go-down-symbolic", "受信の詳細"),
            ("alerts", "security-medium-symbolic", "不審な通信"),
            ("speed", "network-transmit-receive-symbolic", "通信速度の測定"),
        ],
    ),
];

fn setup_binary_path() -> Option<String> {
    if let Ok(p) = std::env::var("SYSTEM_MANAGER_FAN_SETUP") {
        if !p.is_empty() {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        let sib = exe.with_file_name("fan-studio-setup");
        if sib.exists() {
            return Some(sib.to_string_lossy().into_owned());
        }
    }
    None
}

struct CliArgs {
    check: bool,
    setup: bool,
    smoke_test: bool,
    profile: Option<String>,
    background: bool,
}

fn parse_args() -> Result<CliArgs, String> {
    let mut out = CliArgs {
        check: false,
        setup: false,
        smoke_test: false,
        profile: None,
        background: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        if arg == "-h" || arg == "--help" {
            println!("使い方: system-manager [--check] [--setup] [--smoke-test] [--profile <名前>] [--background]");
            std::process::exit(0);
        } else if arg == "--check" {
            out.check = true;
        } else if arg == "--setup" {
            out.setup = true;
        } else if arg == "--smoke-test" {
            out.smoke_test = true;
        } else if arg == "--background" {
            out.background = true;
        } else if let Some(val) = arg.strip_prefix("--profile=") {
            out.profile = Some(val.to_string());
        } else if arg == "--profile" {
            out.profile = Some(it.next().ok_or_else(|| "--profile に値が必要です".to_string())?);
        } else {
            return Err(format!("不明なオプション: {arg}"));
        }
    }
    Ok(out)
}

/// Configure the sidebar navigation `GtkListBox` so Tab focus traversal treats the list
/// as a single focusable item (`GTK_LIST_TAB_ITEM`), preventing `AdwBreakpointBin`'s
/// double `TAB_FORWARD` replay during uncollapse from advancing selection to the next tab
/// while keeping Up/Down arrow navigation intact.
fn configure_sidebar_nav_list(nav_list: &gtk::ListBox) {
    nav_list.add_css_class("navigation-sidebar");
    nav_list.add_css_class("sm-sidebar-list");
    nav_list.set_selection_mode(gtk::SelectionMode::Single);
    nav_list.set_activate_on_single_click(true);
    if nav_list.find_property("tab-behavior").is_some() {
        nav_list.set_property("tab-behavior", gtk::ListTabBehavior::Item);
    }
}

fn should_apply_tab_selection(active: Option<&str>, next: &str) -> bool {
    active != Some(next)
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("エラー: {e}");
            return ExitCode::from(2);
        }
    };

    if args.setup {
        let Some(setup_path) = setup_binary_path() else {
            eprintln!("エラー: 初期設定コマンドが見つかりません");
            return ExitCode::from(1);
        };
        let status = Command::new("/run/wrappers/bin/pkexec")
            .arg(&setup_path)
            .status();
        return match status {
            Ok(st) => ExitCode::from(st.code().unwrap_or(1) as u8),
            Err(_) => ExitCode::from(1),
        };
    }

    if args.check {
        let snapshot = hardware_snapshot(Path::new("/sys/class/hwmon"));
        let mut client = Client::new(SOCKET_PATH);
        let (connected, data, error) = match client.request("status", Map::new()) {
            Ok(status) => {
                let ok = status["ok"].as_bool().unwrap_or(false);
                (ok, status.get("data").cloned(), status.get("error").cloned())
            }
            Err(e) => (false, None, Some(json!(e))),
        };
        client.close();
        let output = json!({
            "hardware": snapshot,
            "backend": {
                "connected": connected,
                "data": data,
                "error": error,
            }
        });
        println!("{output}");
        return ExitCode::SUCCESS;
    }

    if args.background && args.profile.is_none() && !args.smoke_test {
        eprintln!("エラー: --background は --profile と共に指定してください");
        return ExitCode::from(2);
    }

    let mut startup_profile = None;
    if args.profile.is_some() && !args.smoke_test {
        let mut store = ProfileStore::new(None);
        let data = store.load();
        if let Some(err) = store.error {
            eprintln!("エラー: プロファイルファイルが読み込めません: {err}");
            return ExitCode::from(2);
        }
        match StartupProfile::from_data(&data, args.profile.as_deref(), args.smoke_test) {
            Ok(sp) => startup_profile = Some(sp),
            Err(e) => {
                eprintln!("エラー: プロファイルが不正です: {e}");
                return ExitCode::from(2);
            }
        }
    }

    let app_flags = if args.smoke_test {
        gio::ApplicationFlags::NON_UNIQUE
    } else {
        gio::ApplicationFlags::FLAGS_NONE
    };
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(app_flags)
        .build();

    if args.profile.is_some() || args.background {
        if app.register(None::<&gio::Cancellable>).is_err() {
            eprintln!("エラー: アプリを登録できません");
            return ExitCode::from(2);
        }
        if app.is_remote() {
            eprintln!("エラー: 既存のアプリが稼働中です。先に終了してください。");
            return ExitCode::from(2);
        }
    }

    struct AppState {
        window: RefCell<Option<adw::ApplicationWindow>>,
        fans: RefCell<Option<Rc<FanControls>>>,
        network: RefCell<Option<Rc<NetworkPanel>>>,
        timer: RefCell<Option<glib::SourceId>>,
        hold_guard: RefCell<Option<gio::ApplicationHoldGuard>>,
        startup_profile: RefCell<Option<StartupProfile>>,
        last_layout: Cell<LayoutState>,
        background: bool,
        smoke_test: bool,
        closing: Cell<bool>,
    }

    let st = Rc::new(AppState {
        window: RefCell::new(None),
        fans: RefCell::new(None),
        network: RefCell::new(None),
        timer: RefCell::new(None),
        hold_guard: RefCell::new(None),
        startup_profile: RefCell::new(startup_profile),
        last_layout: Cell::new(LayoutState::default()),
        background: args.background && !args.smoke_test,
        smoke_test: args.smoke_test,
        closing: Cell::new(false),
    });

    {
        let st = st.clone();
        app.connect_activate(move |a| {
            if let Some(ref w) = *st.window.borrow() {
                w.present();
                return;
            }
            glib::set_application_name("システム管理");
            if let Some(disp) = gtk::gdk::Display::default() {
                install_styles(&disp);
            }

            let win = adw::ApplicationWindow::builder()
                .application(a)
                .title("システム管理")
                .default_width(1120)
                .default_height(820)
                .build();
            win.set_size_request(MIN_WINDOW_W, MIN_WINDOW_H);
            win.set_icon_name(Some(APP_ID));
            win.add_css_class("system-manager");

            let overlay = adw::ToastOverlay::new();
            win.set_content(Some(&overlay));

            let split = adw::OverlaySplitView::builder()
                .min_sidebar_width(196.0)
                .max_sidebar_width(236.0)
                .sidebar_width_fraction(0.21)
                .enable_show_gesture(true)
                .build();
            split.add_css_class("sm-split");
            overlay.set_child(Some(&split));

            if let Ok(cond) = adw::BreakpointCondition::parse("max-width: 840sp") {
                let bp = adw::Breakpoint::new(cond);
                bp.add_setter(&split, "collapsed", Some(&true.to_value()));
                win.add_breakpoint(bp);
            }

            let sidebar = adw::ToolbarView::new();
            sidebar.add_css_class("sm-sidebar");
            let side_header = adw::HeaderBar::builder()
                .show_title(false)
                .show_end_title_buttons(false)
                .build();
            side_header.add_css_class("sm-sidebar-header");
            sidebar.add_top_bar(&side_header);

            let nav_list = gtk::ListBox::new();
            configure_sidebar_nav_list(&nav_list);

            let footer = make_box(false, 8, "sm-sidebar-footer");
            let emblem = match texture_from_svg_bytes(ICON_SVG, 20, 20) {
                Ok(tex) => gtk::Image::from_paintable(Some(&tex)),
                Err(_) => gtk::Image::from_icon_name(APP_ID),
            };
            emblem.set_pixel_size(20);
            footer.append(&emblem);
            footer.append(&make_label("システム管理", "", false, false, true));
            sidebar.add_bottom_bar(&footer);

            let main = adw::ToolbarView::new();
            main.add_css_class("sm-content-view");
            let header = adw::HeaderBar::new();
            header.add_css_class("sm-content-header");
            let header_title = make_label("アクティビティ", "sm-header-title", false, false, true);
            header.set_title_widget(Some(&header_title));
            let toggle = gtk::ToggleButton::builder()
                .icon_name("sidebar-show-symbolic")
                .tooltip_text("サイドバーを表示")
                .build();
            toggle.add_css_class("flat");
            toggle.add_css_class("sm-toolbar-btn");
            split
                .bind_property("show-sidebar", &toggle, "active")
                .bidirectional()
                .sync_create()
                .build();
            header.pack_start(&toggle);

            let header_actions = gtk::Stack::builder()
                .transition_type(gtk::StackTransitionType::Crossfade)
                .transition_duration(100)
                .vhomogeneous(false)
                .hhomogeneous(false)
                .build();
            header.pack_end(&header_actions);
            main.add_top_bar(&header);

            let sync_traffic_lights = {
                let split_c = split.clone();
                let side_h = side_header.clone();
                let main_h = header.clone();
                move || {
                    let docked = split_c.shows_sidebar() && !split_c.is_collapsed();
                    side_h.set_show_start_title_buttons(docked);
                    main_h.set_show_start_title_buttons(!docked);
                }
            };
            sync_traffic_lights();
            {
                let sync_cb = sync_traffic_lights.clone();
                split.connect_show_sidebar_notify(move |_| sync_cb());
            }
            {
                let sync_cb = sync_traffic_lights;
                split.connect_collapsed_notify(move |_| sync_cb());
            }

            let pages = gtk::Stack::builder()
                .transition_type(gtk::StackTransitionType::Crossfade)
                .transition_duration(130)
                .build();
            main.set_content(Some(&pages));
            split.set_content(Some(&main));

            let activity = ActivityPage::new(win.clone(), overlay.clone());
            let quotas = QuotasPage::new();
            pages.add_named(&activity.widget, Some("activity"));
            pages.add_named(&quotas.widget, Some("quotas"));

            let sync_layout: Rc<dyn Fn()> = {
                let st_c = st.clone();
                let w_c = win.clone();
                let main_c = main.clone();
                let split_c = split.clone();
                let hdr_title_c = header_title.clone();
                let act_c = activity.clone();
                let q_c = quotas.clone();
                Rc::new(move || {
                    let win_w = if w_c.width() > 0 {
                        w_c.width()
                    } else {
                        w_c.default_width()
                    };
                    let win_h = if w_c.height() > 0 {
                        w_c.height()
                    } else {
                        w_c.default_height()
                    };
                    let content_w = if main_c.width() > 0 {
                        main_c.width()
                    } else if split_c.shows_sidebar() && !split_c.is_collapsed() {
                        (win_w - 220).max(320)
                    } else {
                        win_w
                    };
                    let scale = compute_scale(win_w, win_h);
                    let state = LayoutState {
                        win_width: win_w,
                        win_height: win_h,
                        content_width: content_w,
                        scale,
                    };
                    if state == st_c.last_layout.get() {
                        return;
                    }
                    st_c.last_layout.set(state);
                    apply_scale(&gtk::prelude::WidgetExt::display(&w_c), state.scale);
                    hdr_title_c.set_visible(state.content_width >= 430);
                    act_c.apply_layout(state);
                    q_c.apply_layout(state);
                    if let Some(ref fc) = *st_c.fans.borrow() {
                        fc.apply_layout(state);
                    }
                    if let Some(ref np) = *st_c.network.borrow() {
                        np.apply_layout(state);
                    }
                })
            };

            let idle_pending = Rc::new(Cell::new(false));
            let schedule_layout: Rc<dyn Fn()> = {
                let pending = idle_pending;
                let sync = sync_layout.clone();
                Rc::new(move || {
                    if pending.replace(true) {
                        return;
                    }
                    let p = pending.clone();
                    let s = sync.clone();
                    glib::idle_add_local_once(move || {
                        p.set(false);
                        s();
                    });
                })
            };

            {
                let sched = schedule_layout.clone();
                win.connect_realize(move |w| {
                    if let Some(surface) = gtk::prelude::NativeExt::surface(w) {
                        let s1 = sched.clone();
                        surface.connect_width_notify(move |_| s1());
                        let s2 = sched.clone();
                        surface.connect_height_notify(move |_| s2());
                    }
                    sched();
                });
            }
            {
                let sched = schedule_layout.clone();
                win.connect_default_width_notify(move |_| sched());
            }
            {
                let sched = schedule_layout.clone();
                win.connect_default_height_notify(move |_| sched());
            }
            {
                let sched = schedule_layout.clone();
                win.connect_maximized_notify(move |_| sched());
            }
            {
                let sched = schedule_layout.clone();
                win.connect_fullscreened_notify(move |_| sched());
            }
            {
                let sched = schedule_layout.clone();
                split.connect_show_sidebar_notify(move |_| sched());
            }
            {
                let sched = schedule_layout;
                split.connect_collapsed_notify(move |_| sched());
            }
            sync_layout();

            header_actions.add_named(&activity.toolbar, Some("activity"));

            let quotas_refresh = gtk::Button::from_icon_name("view-refresh-symbolic");
            quotas_refresh.add_css_class("flat");
            quotas_refresh.add_css_class("sm-toolbar-btn");
            quotas_refresh.set_tooltip_text(Some("今すぐ更新"));
            {
                let q_c = quotas.clone();
                quotas_refresh.connect_clicked(move |_| q_c.refresh(true));
            }
            header_actions.add_named(&quotas_refresh, Some("quotas"));

            let mut nav_rows: HashMap<&'static str, gtk::ListBoxRow> = HashMap::new();
            let mut row_meta: HashMap<i32, (&'static str, &'static str)> = HashMap::new();
            let active_tab: Rc<Cell<Option<&'static str>>> = Rc::new(Cell::new(None));
            let setup_path = setup_binary_path();

            for (sec_idx, &(group_title, items)) in SECTIONS.iter().enumerate() {
                let sec_row = gtk::ListBoxRow::builder()
                    .selectable(false)
                    .activatable(false)
                    .focusable(false)
                    .build();
                sec_row.add_css_class("sm-sidebar-section-row");
                let sec_cls = if sec_idx == 0 {
                    "sm-sidebar-section first"
                } else {
                    "sm-sidebar-section"
                };
                sec_row.set_child(Some(&make_label(group_title, sec_cls, false, false, false)));
                nav_list.append(&sec_row);

                for &(name, icon, title) in items {
                    let row = gtk::ListBoxRow::new();
                    row.add_css_class("sm-sidebar-row");
                    let content_box = make_box(false, 9, "");
                    content_box.set_valign(gtk::Align::Center);
                    let img = gtk::Image::from_icon_name(icon);
                    img.add_css_class("sm-sidebar-icon");
                    content_box.append(&img);
                    content_box.append(&make_label(title, "sm-sidebar-label", false, false, true));
                    row.set_child(Some(&content_box));
                    nav_list.append(&row);
                    row_meta.insert(row.index(), (name, title));
                    nav_rows.insert(name, row);
                }
            }

            {
                let st_c = st.clone();
                let a_c = a.clone();
                let w_c = win.clone();
                let ov_c = overlay.clone();
                let split_c = split.clone();
                let pages_c = pages.clone();
                let actions_c = header_actions.clone();
                let title_c = header_title.clone();
                let act_c = activity.clone();
                let q_c = quotas.clone();
                let setup_c = setup_path.clone();
                let active_tab_c = active_tab.clone();

                nav_list.connect_row_selected(move |_, selected| {
                    let Some(row) = selected else {
                        return;
                    };
                    let Some(&(name, title)) = row_meta.get(&row.index()) else {
                        return;
                    };
                    if !should_apply_tab_selection(active_tab_c.get(), name) {
                        if split_c.is_collapsed() {
                            split_c.set_show_sidebar(false);
                        }
                        return;
                    }
                    active_tab_c.set(Some(name));
                    title_c.set_label(title);
                    if name == "fan" {
                        if st_c.fans.borrow().is_none() {
                            let a_quit = a_c.clone();
                            let st_q = st_c.clone();
                            let sp = st_c.startup_profile.borrow_mut().take();
                            let fc = FanControls::new(
                                w_c.clone(),
                                ov_c.clone(),
                                Rc::new(move || {
                                    let _ = st_q.hold_guard.borrow_mut().take();
                                    a_quit.quit();
                                }),
                                setup_c.clone(),
                                sp,
                                st_c.background,
                            );
                            fc.apply_layout(st_c.last_layout.get());
                            pages_c.add_named(&fc.widget, Some("fan"));
                            actions_c.add_named(&fc.toolbar, Some("fan"));
                            *st_c.fans.borrow_mut() = Some(fc);
                        }
                        pages_c.set_visible_child_name("fan");
                        actions_c.set_visible_child_name("fan");
                    } else if name == "activity" {
                        pages_c.set_visible_child_name("activity");
                        actions_c.set_visible_child_name("activity");
                        act_c.refresh();
                    } else if name == "quotas" {
                        pages_c.set_visible_child_name("quotas");
                        actions_c.set_visible_child_name("quotas");
                        q_c.refresh(false);
                    } else {
                        if st_c.network.borrow().is_none() {
                            let np = NetworkPanel::new();
                            np.apply_layout(st_c.last_layout.get());
                            pages_c.add_named(&np.widget, Some("network"));
                            actions_c.add_named(&np.toolbar, Some("network"));
                            np.start();
                            *st_c.network.borrow_mut() = Some(np);
                        }
                        if let Some(ref np) = *st_c.network.borrow() {
                            np.navigate(name);
                        }
                        pages_c.set_visible_child_name("network");
                        actions_c.set_visible_child_name("network");
                    }
                    if split_c.is_collapsed() {
                        split_c.set_show_sidebar(false);
                    }
                });
            }

            let scroll = gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Never)
                .vexpand(true)
                .child(&nav_list)
                .build();
            sidebar.set_content(Some(&scroll));
            split.set_sidebar(Some(&sidebar));

            let do_close = {
                let st_c = st.clone();
                let a_c = a.clone();
                move || {
                    if st_c.closing.get() {
                        return;
                    }
                    st_c.closing.set(true);
                    if let Some(ref fc) = *st_c.fans.borrow() {
                        fc.close();
                    } else {
                        let _ = st_c.hold_guard.borrow_mut().take();
                        a_c.quit();
                    }
                }
            };

            let quit_action = gio::SimpleAction::new("quit", None);
            {
                let dc = do_close.clone();
                quit_action.connect_activate(move |_, _| dc());
            }
            a.add_action(&quit_action);
            a.set_accels_for_action("app.quit", &["<Ctrl>q"]);

            {
                let st_c = st.clone();
                let dc = do_close.clone();
                win.connect_close_request(move |w| {
                    if st_c.background {
                        w.set_visible(false);
                    } else {
                        dc();
                    }
                    glib::Propagation::Stop
                });
            }

            let initial = if st.startup_profile.borrow().is_some() {
                "fan"
            } else {
                "activity"
            };
            if let Some(r) = nav_rows.get(initial) {
                nav_list.select_row(Some(r));
            }

            {
                let w_c = win.clone();
                let p_c = pages.clone();
                let act_c = activity.clone();
                let q_c = quotas.clone();
                let sync_c = sync_layout;
                let tid = glib::timeout_add_local(Duration::from_millis(250), move || {
                    if w_c.is_visible() {
                        sync_c();
                        match p_c.visible_child_name().as_deref() {
                            Some("activity") => act_c.tick(),
                            Some("quotas") => q_c.refresh(false),
                            _ => {}
                        }
                    }
                    glib::ControlFlow::Continue
                });
                *st.timer.borrow_mut() = Some(tid);
            }

            if st.background {
                *st.hold_guard.borrow_mut() = Some(a.hold());
            } else {
                win.present();
            }
            if st.smoke_test {
                let dc = do_close.clone();
                glib::timeout_add_seconds_local_once(3, move || dc());
            }
            *st.window.borrow_mut() = Some(win);
        });
    }

    {
        let st = st.clone();
        app.connect_shutdown(move |_| {
            if let Some(id) = st.timer.borrow_mut().take() {
                id.remove();
            }
            if let Some(ref np) = *st.network.borrow() {
                np.close();
            }
            if let Some(ref fc) = *st.fans.borrow() {
                fc.shutdown_sync();
            }
        });
    }

    let _ = Duration::from_secs(0);
    app.run_with_args(&["system-manager"]);
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_selection_guard_skips_redundant_active_tab() {
        assert!(should_apply_tab_selection(None, "activity"));
        assert!(!should_apply_tab_selection(Some("activity"), "activity"));
        assert!(should_apply_tab_selection(Some("activity"), "fan"));
    }

    #[test]
    fn configure_sidebar_nav_list_sets_item_tab_behavior() {
        if gtk::init().is_err() {
            return;
        }
        let list = gtk::ListBox::new();
        configure_sidebar_nav_list(&list);
        assert!(list.has_css_class("navigation-sidebar"));
        assert!(list.has_css_class("sm-sidebar-list"));
        assert_eq!(list.selection_mode(), gtk::SelectionMode::Single);
        assert!(list.activates_on_single_click());
        if list.find_property("tab-behavior").is_some() {
            assert_eq!(
                list.property::<gtk::ListTabBehavior>("tab-behavior"),
                gtk::ListTabBehavior::Item
            );
        }
    }
}
