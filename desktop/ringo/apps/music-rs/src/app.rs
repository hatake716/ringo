//! MusicApp (Adw.Application): CSS・アイコン・Liquid Glass・ショートカット・--self-check。

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;
use gtk::gdk;
use gtk::gio;
use gtk::glib;

use crate::common::{log, APP_ID};
use crate::context::{AppContext, NavParams};
use crate::equalizer::EqualizerWindow;
use crate::glass::{self, GlassStyle};
use crate::miniplayer::MiniPlayer;
use crate::window::MusicWindow;

const CSS_BASE: &str = include_str!("../assets/style/base.css");
const CSS_SHELL: &str = include_str!("../assets/style/shell.css");
const CSS_PAGES: &str = include_str!("../assets/style/pages.css");
const CSS_PLAYER: &str = include_str!("../assets/style/player.css");

const SEEK_STEP: f64 = 10.0;
const VOLUME_STEP: f64 = 2.0;

pub struct CliOptions {
    pub socket: Option<String>,
    pub page: Option<String>,
    pub self_check: bool,
}

pub fn parse_args() -> CliOptions {
    let mut opts = CliOptions {
        socket: None,
        page: None,
        self_check: false,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--socket" => opts.socket = args.next(),
            "--page" => opts.page = args.next(),
            "--self-check" => opts.self_check = true,
            _ => {}
        }
    }
    opts
}

pub fn run_self_check() -> i32 {
    // 1. 4 つの CSS を検証 (ディスプレイがある環境では CssProvider で構文検証)
    if gtk::init().is_ok() {
        let mut css_errors = Vec::new();
        for (name, content) in [
            ("base", CSS_BASE),
            ("shell", CSS_SHELL),
            ("pages", CSS_PAGES),
            ("player", CSS_PLAYER),
        ] {
            let provider = gtk::CssProvider::new();
            let errs = Rc::new(RefCell::new(Vec::new()));
            let errs_c = Rc::clone(&errs);
            provider.connect_parsing_error(move |_, section, err| {
                errs_c
                    .borrow_mut()
                    .push(format!("{name}:{}: {err}", section.start_location().lines() + 1));
            });
            provider.load_from_string(content);
            css_errors.extend(errs.borrow().iter().cloned());
        }
        if !css_errors.is_empty() {
            eprintln!("self-check: CSS 解析エラー: {}", css_errors.join("; "));
            return 1;
        }
    } else {
        for (name, content) in [
            ("base", CSS_BASE),
            ("shell", CSS_SHELL),
            ("pages", CSS_PAGES),
            ("player", CSS_PLAYER),
        ] {
            if content.trim().is_empty() {
                eprintln!("self-check: {name}.css が空です");
                return 1;
            }
        }
    }

    // 2. gdk-pixbuf フォーマット確認 (png / jpeg / svg / webp)
    let formats: Vec<String> = gdk_pixbuf::Pixbuf::formats()
        .into_iter()
        .filter_map(|f| f.name().map(|s| s.to_string()))
        .collect();
    let require_webp = std::env::var("CLIAMP_MUSIC_REQUIRE_WEBP").as_deref() == Ok("1");
    for req in ["png", "jpeg", "svg"] {
        if !formats.iter().any(|f| f == req) {
            eprintln!("self-check: gdk-pixbuf に {req} ローダーがありません");
            return 1;
        }
    }
    if require_webp && !formats.iter().any(|f| f == "webp") {
        eprintln!("self-check: gdk-pixbuf に webp ローダーがありません");
        return 1;
    }

    eprintln!("self-check: ok");
    0
}

fn load_css_for_display(display: &gdk::Display) {
    glass::ensure_matugen_live_reload(display);
    let settings = gtk::Settings::for_display(display);
    for content in [CSS_BASE, CSS_SHELL, CSS_PAGES, CSS_PLAYER] {
        let provider = gtk::CssProvider::new();
        settings
            .bind_property("gtk-interface-color-scheme", &provider, "prefers-color-scheme")
            .sync_create()
            .build();
        provider.load_from_string(content);
        gtk::style_context_add_provider_for_display(
            display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_USER + 1,
        );
    }
}

fn install_glass(display: &gdk::Display) -> Vec<GlassStyle> {
    let Some(settings) = glass::find_settings("cliamp-music") else {
        return Vec::new();
    };
    let priority = gtk::STYLE_PROVIDER_PRIORITY_USER + 2;
    let surfaces: &[(&[&str], (u8, u8, u8), (u8, u8, u8))] = &[
        (
            &["window.music.music-window"],
            (255, 255, 255),
            (28, 29, 33),
        ),
        (
            &[
                "window.music overlay-split-view.music-split > .sidebar-pane",
                "window.music overlay-split-view.music-split > widget.background",
                "window.music overlay-split-view.music-panel-split > .sidebar-pane",
                "window.music overlay-split-view.music-panel-split > widget.background",
            ],
            (242, 242, 246),
            (41, 43, 50),
        ),
        (
            &["window.music box.music-player-bar"],
            (250, 250, 252),
            (48, 49, 57),
        ),
    ];
    let mut out = Vec::new();
    for &(sels, light, dark) in surfaces {
        if let Some(g) = glass::install(display, Some(&settings), sels.to_vec(), light, dark, priority) {
            out.push(g);
        }
    }
    out
}

fn add_icon_paths(display: &gdk::Display) {
    let theme = gtk::IconTheme::for_display(display);
    if let Ok(dir) = std::env::var("CLIAMP_MUSIC_ICONS_DIR") {
        if !dir.is_empty() {
            theme.add_search_path(&dir);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(prefix) = exe.parent().and_then(|p| p.parent()) {
            let share_icons = prefix.join("share").join("icons");
            if share_icons.is_dir() {
                theme.add_search_path(&share_icons);
            }
        }
    }
    let dev_icons = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/icons");
    if dev_icons.is_dir() {
        theme.add_search_path(&dev_icons);
    }
}

pub fn run(opts: CliOptions) -> i32 {
    if opts.self_check {
        return run_self_check();
    }

    let app_id = std::env::var("CLIAMP_MUSIC_APP_ID")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| APP_ID.to_string());
    let mut flags = gio::ApplicationFlags::HANDLES_COMMAND_LINE;
    if std::env::var("CLIAMP_MUSIC_NON_UNIQUE").as_deref() == Ok("1") {
        flags |= gio::ApplicationFlags::NON_UNIQUE;
    }

    let app = adw::Application::builder()
        .application_id(&app_id)
        .flags(flags)
        .build();

    let ctx_cell: Rc<RefCell<Option<AppContext>>> = Rc::new(RefCell::new(None));
    let main_win_cell: Rc<RefCell<Option<MusicWindow>>> = Rc::new(RefCell::new(None));
    let mini_win_cell: Rc<RefCell<Option<adw::Window>>> = Rc::new(RefCell::new(None));
    let eq_win_cell: Rc<RefCell<Option<adw::Window>>> = Rc::new(RefCell::new(None));
    let glass_cell: Rc<RefCell<Vec<GlassStyle>>> = Rc::new(RefCell::new(Vec::new()));

    let socket_opt = opts.socket.clone();
    let page_opt = opts.page.clone();

    let activate_app = {
        let ctx_cell = Rc::clone(&ctx_cell);
        let main_win_cell = Rc::clone(&main_win_cell);
        let mini_win_cell = Rc::clone(&mini_win_cell);
        let eq_win_cell = Rc::clone(&eq_win_cell);
        let glass_cell = Rc::clone(&glass_cell);
        move |app: &adw::Application| {
            if let Some(ref mw) = *main_win_cell.borrow() {
                mw.window.present();
                return;
            }
            if let Some(display) = gdk::Display::default() {
                add_icon_paths(&display);
                load_css_for_display(&display);
                *glass_cell.borrow_mut() = install_glass(&display);
            }

            let ctx = AppContext::new(socket_opt.clone());
            *ctx_cell.borrow_mut() = Some(ctx.clone());

            let mw = MusicWindow::new(app, ctx.clone(), page_opt.clone());
            *main_win_cell.borrow_mut() = Some(mw.clone());

            let open_mini = {
                let ctx = ctx.clone();
                let mini_cell = Rc::clone(&mini_win_cell);
                move || {
                    if let Some(ref w) = *mini_cell.borrow() {
                        w.present();
                        return;
                    }
                    let mp = MiniPlayer::new(ctx.clone());
                    let cell_c = Rc::clone(&mini_cell);
                    mp.window.connect_close_request(move |_| {
                        *cell_c.borrow_mut() = None;
                        glib::Propagation::Proceed
                    });
                    mp.window.present();
                    *mini_cell.borrow_mut() = Some(mp.window);
                }
            };

            let open_eq = {
                let ctx = ctx.clone();
                let eq_cell = Rc::clone(&eq_win_cell);
                let mw_c = mw.clone();
                move || {
                    if let Some(ref w) = *eq_cell.borrow() {
                        w.present();
                        return;
                    }
                    let eq = EqualizerWindow::new(ctx.clone(), Some(&mw_c.window));
                    let cell_c = Rc::clone(&eq_cell);
                    eq.window.connect_close_request(move |_| {
                        *cell_c.borrow_mut() = None;
                        glib::Propagation::Proceed
                    });
                    eq.window.present();
                    *eq_cell.borrow_mut() = Some(eq.window);
                }
            };

            ctx.set_secondary_window_hooks(open_mini.clone(), open_eq.clone());
            install_app_actions(app, &ctx, &mw, open_mini, open_eq);

            ctx.client().start();
            ctx.start_sync();
            mw.window.present();
        }
    };

    let act_for_cmd = activate_app.clone();
    app.connect_command_line(move |a, _| {
        act_for_cmd(a);
        0
    });
    app.connect_activate(move |a| {
        activate_app(a);
    });

    let ctx_shut = Rc::clone(&ctx_cell);
    app.connect_shutdown(move |_| {
        if let Some(ref ctx) = *ctx_shut.borrow() {
            ctx.stop_sync();
            ctx.client().stop();
        }
        log("shutdown complete");
    });

    app.run().into()
}

fn install_app_actions(
    app: &adw::Application,
    ctx: &AppContext,
    mw: &MusicWindow,
    open_mini: impl Fn() + 'static,
    open_eq: impl Fn() + 'static,
) {
    let add = |name: &str, accels: &[&str], f: Box<dyn Fn()>| {
        let act = gio::SimpleAction::new(name, None);
        act.connect_activate(move |_, _| f());
        app.add_action(&act);
        if !accels.is_empty() {
            app.set_accels_for_action(&format!("app.{name}"), accels);
        }
    };

    {
        let st = ctx.store();
        add("play-pause", &[], Box::new(move || st.toggle()));
    }
    {
        let st = ctx.store();
        add("next", &["<Control>Right"], Box::new(move || st.next()));
    }
    {
        let st = ctx.store();
        add("previous", &["<Control>Left"], Box::new(move || st.prev()));
    }
    {
        let st = ctx.store();
        add(
            "seek-forward",
            &["<Shift><Control>Right"],
            Box::new(move || st.seek_by(SEEK_STEP)),
        );
    }
    {
        let st = ctx.store();
        add(
            "seek-backward",
            &["<Shift><Control>Left"],
            Box::new(move || st.seek_by(-SEEK_STEP)),
        );
    }
    {
        let st = ctx.store();
        add(
            "volume-up",
            &["<Control>Up"],
            Box::new(move || st.volume_step(VOLUME_STEP)),
        );
    }
    {
        let st = ctx.store();
        add(
            "volume-down",
            &["<Control>Down"],
            Box::new(move || st.volume_step(-VOLUME_STEP)),
        );
    }
    {
        let st = ctx.store();
        add("stop", &["<Control>period"], Box::new(move || st.stop()));
    }
    {
        let m = mw.clone();
        add(
            "reveal-current",
            &["<Control>l"],
            Box::new(move || m.navigate("nowplaying", NavParams::default())),
        );
    }
    {
        let m = mw.clone();
        add(
            "search",
            &["<Control>f"],
            Box::new(move || m.navigate("search", NavParams::default())),
        );
    }
    {
        let m = mw.clone();
        add(
            "show-queue",
            &["<Control><Alt>u"],
            Box::new(move || m.toggle_panel("queue")),
        );
    }
    {
        let m = mw.clone();
        add(
            "show-lyrics",
            &["<Shift><Control>l"],
            Box::new(move || m.toggle_panel("lyrics")),
        );
    }
    {
        let m = mw.clone();
        add(
            "fullscreen-player",
            &["<Shift><Control>f"],
            Box::new(move || m.show_fullscreen(true)),
        );
    }
    add("miniplayer", &["<Shift><Control>m"], Box::new(open_mini));
    add("equalizer", &["<Control><Alt>e"], Box::new(open_eq));
    {
        let m = mw.clone();
        add(
            "refresh",
            &["<Control>r"],
            Box::new(move || m.refresh_current_page()),
        );
    }
    {
        let m = mw.clone();
        add(
            "main-window",
            &["<Control>0"],
            Box::new(move || m.window.present()),
        );
    }
    {
        let a = app.clone();
        add("quit", &["<Control>q"], Box::new(move || a.quit()));
    }
    app.set_accels_for_action("window.close", &["<Control>w"]);
}
