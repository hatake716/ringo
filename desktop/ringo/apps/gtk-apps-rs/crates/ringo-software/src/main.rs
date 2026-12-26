//! Ringo Software (`org.ringo.Software`) — Native Rust macOS App Store-style Flatpak store.

mod appstream;
mod declarative;
mod flatpak;
mod flathub;
mod model;
mod ui;

use std::cell::RefCell;
use std::process::ExitCode;
use std::rc::Rc;

use adw::prelude::*;
use common_glass as glass;

use crate::ui::{LaunchTarget, StoreController};

const APP_ID: &str = "org.ringo.Software";
const STYLE_CSS: &str = include_str!("style.css");
const GLASS_SELECTORS: &[&str] = &[".app-store-sidebar"];
const GLASS_LIGHT_RGB: (u8, u8, u8) = (242, 242, 247);
const GLASS_DARK_RGB: (u8, u8, u8) = (37, 39, 46);

fn parse_uri_or_path(raw: &str) -> LaunchTarget {
    if let Some(rest) = raw.strip_prefix("appstream://") {
        let id = rest.trim_matches('/').trim_end_matches(".desktop");
        if !id.is_empty() {
            return LaunchTarget::Details(id.to_string());
        }
    }
    if raw.starts_with("flatpak+https://")
        || raw.ends_with(".flatpakref")
        || raw.ends_with(".flatpak")
        || raw.ends_with(".flatpakrepo")
    {
        return LaunchTarget::InstallFile(raw.to_string());
    }
    if let Some(path) = raw.strip_prefix("file://") {
        return LaunchTarget::InstallFile(path.to_string());
    }
    LaunchTarget::Details(raw.to_string())
}

fn install_styles(display: &gtk::gdk::Display) -> Option<glass::GlassStyle> {
    let provider = gtk::CssProvider::new();
    glass::bind_color_scheme(display, &provider);
    provider.load_from_string(STYLE_CSS);
    gtk::style_context_add_provider_for_display(
        display,
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_USER + 1,
    );

    glass::install(
        display,
        glass::find_settings("ringo-software"),
        GLASS_SELECTORS,
        GLASS_LIGHT_RGB,
        GLASS_DARK_RGB,
        gtk::STYLE_PROVIDER_PRIORITY_USER + 2,
    )
}

fn run_self_check() -> Result<(), String> {
    if gtk::init().is_ok() {
        app_common::validate_css(STYLE_CSS)
            .map_err(|e| format!("CSS validation error: {}", e.join("; ")))?;
    }
    // Verify AppStream parser and search engine on an in-memory sample.
    let xml = r#"<components><component type="desktop-application">
        <id>org.ringo.SelfCheck</id>
        <name xml:lang="ja">セルフチェック</name>
        <summary xml:lang="ja">テスト</summary>
        <categories><category>Development</category></categories>
    </component></components>"#
        .as_bytes();
    let apps = appstream::parse_appstream_bytes(xml, "flathub", std::path::Path::new("/nonexistent"));
    if apps.len() != 1 || apps[0].name != "セルフチェック" {
        return Err("AppStream parser self-check failed".to_string());
    }
    if appstream::search_apps(&apps, "セルフ").len() != 1 {
        return Err("AppStream search self-check failed".to_string());
    }
    // Verify declarative Flatpak manifest mutation round-trip.
    let empty = declarative::FlatpakAppsManifest::default();
    let installed = declarative::apply_op_to_manifest(
        &empty,
        None,
        &declarative::DeclarativeOp::InstallApp {
            app_id: "org.ringo.SelfCheck".to_string(),
            origin: "flathub".to_string(),
            scope: model::InstallScope::User,
            add_remote_url: None,
        },
    )
    .map_err(|e| format!("Declarative install self-check failed: {e}"))?;
    if installed.user_apps.len() != 1 || installed.user_apps[0].app_id != "org.ringo.SelfCheck" {
        return Err("Declarative install manifest state mismatch".to_string());
    }
    let removed = declarative::apply_op_to_manifest(
        &installed,
        None,
        &declarative::DeclarativeOp::UninstallApp {
            app_id: "org.ringo.SelfCheck".to_string(),
            scope: model::InstallScope::User,
        },
    )
    .map_err(|e| format!("Declarative uninstall self-check failed: {e}"))?;
    if !removed.user_apps.is_empty() {
        return Err("Declarative uninstall manifest state mismatch".to_string());
    }
    Ok(())
}

fn main() -> ExitCode {
    let mut smoke_test = false;
    let mut initial_target = LaunchTarget::Default;
    let mut args = std::env::args().skip(1);

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--version" => {
                println!("ringo-software {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            "--help" | "-h" => {
                println!(
                    "ringo-software [--self-check] [--smoke-test] [--updates] [--search <query>] [--details <app-id>] [<uri-or-file>]"
                );
                return ExitCode::SUCCESS;
            }
            "--self-check" => {
                return match run_self_check() {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(e) => {
                        eprintln!("ringo-software self-check failed: {e}");
                        ExitCode::FAILURE
                    }
                };
            }
            "--smoke-test" => smoke_test = true,
            "--updates" => initial_target = LaunchTarget::Updates,
            "--search" => {
                if let Some(q) = args.next() {
                    initial_target = LaunchTarget::Search(q);
                }
            }
            "--details" => {
                if let Some(id) = args.next() {
                    initial_target = LaunchTarget::Details(id);
                }
            }
            other if !other.starts_with('-') => {
                initial_target = parse_uri_or_path(other);
            }
            other => {
                eprintln!("ringo-software: unknown option: {other}");
                return ExitCode::from(2);
            }
        }
    }

    let flags = if smoke_test {
        gio::ApplicationFlags::NON_UNIQUE | gio::ApplicationFlags::HANDLES_OPEN
    } else {
        gio::ApplicationFlags::HANDLES_OPEN
    };

    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(flags)
        .build();

    let ctrl_slot: Rc<RefCell<Option<Rc<StoreController>>>> = Rc::new(RefCell::new(None));
    let glass_slot: Rc<RefCell<Option<glass::GlassStyle>>> = Rc::new(RefCell::new(None));
    let init_slot: Rc<RefCell<Option<LaunchTarget>>> = Rc::new(RefCell::new(Some(initial_target)));

    {
        let ctrl_slot = Rc::clone(&ctrl_slot);
        let glass_slot = Rc::clone(&glass_slot);
        let init_slot = Rc::clone(&init_slot);
        app.connect_activate(move |a| {
            if let Some(ref existing) = *ctrl_slot.borrow() {
                existing.window.present();
                return;
            }
            if let Some(disp) = gtk::gdk::Display::default() {
                *glass_slot.borrow_mut() = install_styles(&disp);
            }
            let target = init_slot
                .borrow_mut()
                .take()
                .unwrap_or(LaunchTarget::Default);
            let ctrl = StoreController::build(a, target, smoke_test);
            ctrl.window.present();
            *ctrl_slot.borrow_mut() = Some(ctrl);

            if smoke_test {
                let app_clone = a.clone();
                glib::timeout_add_local_once(std::time::Duration::from_millis(250), move || {
                    app_clone.quit();
                });
            }
        });
    }

    {
        let ctrl_slot = Rc::clone(&ctrl_slot);
        let glass_slot = Rc::clone(&glass_slot);
        app.connect_open(move |a, files, _| {
            let target = files
                .first()
                .map(|f| {
                    if let Some(p) = f.path() {
                        parse_uri_or_path(&p.to_string_lossy())
                    } else {
                        parse_uri_or_path(&f.uri())
                    }
                })
                .unwrap_or(LaunchTarget::Default);

            if let Some(ref existing) = *ctrl_slot.borrow() {
                existing.window.present();
                existing.handle_launch_target(target);
                return;
            }
            if let Some(disp) = gtk::gdk::Display::default() {
                *glass_slot.borrow_mut() = install_styles(&disp);
            }
            let ctrl = StoreController::build(a, target, smoke_test);
            ctrl.window.present();
            *ctrl_slot.borrow_mut() = Some(ctrl);
        });
    }

    let code = app.run_with_args::<&str>(&[]);
    if code.value() == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stylesheet_is_valid() {
        if gtk::init().is_err() {
            return;
        }
        assert!(
            app_common::validate_css(STYLE_CSS).is_ok(),
            "style.css failed GTK4 CSS validation: {:?}",
            app_common::validate_css(STYLE_CSS)
        );
    }

    #[test]
    fn stylesheet_prevents_sidebar_and_chrome_regressions() {
        assert!(STYLE_CSS.contains("searchentry.app-store-search {"));
        assert!(STYLE_CSS.contains("searchentry.app-store-search > text {"));
        let search_block = STYLE_CSS
            .split("searchentry.app-store-search {")
            .nth(1)
            .and_then(|s| s.split('}').next())
            .expect("searchentry.app-store-search rule block missing");
        assert!(
            search_block.contains("min-width: 0;"),
            "searchentry.app-store-search must set min-width: 0 to stay inside the sidebar"
        );
        let search_text_block = STYLE_CSS
            .split("searchentry.app-store-search > text {")
            .nth(1)
            .and_then(|s| s.split('}').next())
            .expect("searchentry.app-store-search > text rule block missing");
        assert!(
            search_text_block.contains("min-width: 0;"),
            "searchentry.app-store-search > text must set min-width: 0"
        );

        let sep_row_block = STYLE_CSS
            .split(".app-store-nav-sep-row:hover {")
            .nth(1)
            .and_then(|s| s.split('}').next())
            .expect(".app-store-nav-sep-row rule block missing");
        assert!(
            sep_row_block.contains("min-height: 0;"),
            "sidebar separator row must override row min-height to 0"
        );

        assert!(
            STYLE_CSS.contains("toolbarview > .top-bar")
                && STYLE_CSS.contains("background-color: transparent;"),
            "stylesheet must reset global toolbarview > .top-bar glass chrome"
        );

        for unsupported in [
            "backdrop-filter:",
            "gap:",
            "object-fit:",
            "user-select:",
            "white-space:",
            "text-overflow:",
            "z-index:",
        ] {
            assert!(
                !STYLE_CSS.contains(unsupported),
                "unsupported web CSS property found in GTK4 stylesheet: {unsupported}"
            );
        }
    }

    #[test]
    fn parses_appstream_and_flatpak_uris() {
        assert!(matches!(
            parse_uri_or_path("appstream://org.blender.Blender.desktop"),
            LaunchTarget::Details(id) if id == "org.blender.Blender"
        ));
        assert!(matches!(
            parse_uri_or_path("/tmp/demo.flatpakref"),
            LaunchTarget::InstallFile(p) if p == "/tmp/demo.flatpakref"
        ));
    }
}
