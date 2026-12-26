//! `ringo-terminal` — Pure-Rust Ghostty-compatible terminal emulator optimized for Ringo.

mod sidebar;
mod split;
mod surface;
mod tabbar;
mod theme;
mod window;

use std::cell::RefCell;
use std::process::ExitCode;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use ringo_term_config::cli::HELP_TEXT;
use ringo_term_config::config::{default_config_home, default_state_home, main_config_path, seed_default_config};
use ringo_term_config::{
    builtin_theme_names, load_active_accent_bundle, parse_cli, Action, CliAction, CliCommand,
    Config,
};

use crate::theme::ThemeCoordinator;
use crate::window::TerminalWindow;

const APP_ID: &str = "org.ringo.Terminal";
const STYLE_CSS: &str = include_str!("style.css");

fn run_action(action: CliAction) -> ExitCode {
    match action {
        CliAction::Version => {
            println!("ringo-terminal {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        CliAction::Help => {
            print!("{HELP_TEXT}");
            ExitCode::SUCCESS
        }
        CliAction::ShowConfig => {
            let cfg = Config::load_default(&[]);
            print!("{}", cfg.format_show_config());
            ExitCode::SUCCESS
        }
        CliAction::ValidateConfig => {
            let cfg = Config::load_default(&[]);
            if cfg.config_warnings.is_empty() {
                ExitCode::SUCCESS
            } else {
                for w in &cfg.config_warnings {
                    eprintln!("config warning: {w}");
                }
                ExitCode::from(1)
            }
        }
        CliAction::ListActions => {
            for a in Action::all_names() {
                println!("{a}");
            }
            ExitCode::SUCCESS
        }
        CliAction::ListKeybinds => {
            let cfg = Config::load_default(&[]);
            for kb in &cfg.keybinds {
                println!("{} = {:?}", kb.spec.display(), kb.action);
            }
            ExitCode::SUCCESS
        }
        CliAction::ListThemes => {
            for t in builtin_theme_names() {
                println!("{t}");
            }
            ExitCode::SUCCESS
        }
        CliAction::ListColors => {
            let bundle = load_active_accent_bundle(&default_state_home(), None);
            println!("bundle: {} ({})", bundle.label, bundle.mode);
            println!("light accent: {}", bundle.light_accent.hex());
            println!("dark  accent: {}", bundle.dark_accent.hex());
            for (idx, c) in bundle.dark.palette.iter().enumerate() {
                println!("dark  palette {idx:2}: {}", c.hex());
            }
            ExitCode::SUCCESS
        }
        CliAction::ListFonts => {
            let cfg = Config::load_default(&[]);
            for f in &cfg.font_families {
                println!("{f}");
            }
            ExitCode::SUCCESS
        }
        CliAction::EditConfig => {
            let cfg_home = default_config_home();
            let _ = seed_default_config(&cfg_home);
            let cfg_path = main_config_path(&cfg_home);
            let editor = std::env::var("EDITOR").unwrap_or_else(|_| "ringo-text-editor".to_string());
            match std::process::Command::new(editor).arg(cfg_path).status() {
                Ok(s) if s.success() => ExitCode::SUCCESS,
                _ => ExitCode::from(1),
            }
        }
        CliAction::Boo => {
            println!("  .---.");
            println!(" / o o \\   ringo-terminal");
            println!(" |  >  |   100% Pure Rust");
            println!("  '-v-'");
            ExitCode::SUCCESS
        }
    }
}

fn validate_css(css: &str) -> Result<(), Vec<String>> {
    let errors: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let provider = gtk::CssProvider::new();
    let errs = Rc::clone(&errors);
    provider.connect_parsing_error(move |_, section, err| {
        errs.borrow_mut().push(format!(
            "line {}: {}",
            section.start_location().lines() + 1,
            err.message()
        ));
    });
    provider.load_from_string(css);
    let collected = errors.borrow().clone();
    if collected.is_empty() {
        Ok(())
    } else {
        Err(collected)
    }
}

fn run_self_check() -> Result<(), String> {
    let cfg = Config::default();
    if cfg.font_families.is_empty() {
        return Err("default font families empty".into());
    }
    if gtk::init().is_ok() {
        validate_css(STYLE_CSS).map_err(|e| format!("CSS error: {}", e.join("; ")))?;
        validate_css(&crate::theme::sample_glass_css())
            .map_err(|e| format!("Glass CSS error: {}", e.join("; ")))?;
        crate::surface::self_check_metrics(&cfg)?;
        crate::split::self_check_splits()?;
        crate::tabbar::self_check_tabbar()?;
    }
    let mut term = ringo_vt::Terminal::new(10, 40, 100);
    term.feed("ringo-terminal 日本語 OK\r\n".as_bytes());
    if !term.grid().screen[0].text_trimmed().contains("日本語") {
        return Err("VT Japanese render failed".into());
    }
    let bundle = load_active_accent_bundle(&default_state_home(), Some("blue"));
    if bundle.dark.foreground.contrast_ratio(bundle.dark.background) < 7.0 {
        return Err("dark accent contrast below 7.0".into());
    }
    Ok(())
}

fn main() -> ExitCode {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let parsed = match parse_cli(&raw_args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("ringo-terminal: {e}");
            return ExitCode::from(2);
        }
    };

    let (command, working_dir, overrides, smoke_test, self_check) = match parsed {
        CliCommand::Action(act) => return run_action(act),
        CliCommand::Run {
            command,
            working_dir,
            overrides,
            smoke_test,
            self_check,
        } => (command, working_dir, overrides, smoke_test, self_check),
    };

    if self_check {
        return match run_self_check() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("ringo-terminal self-check failed: {e}");
                ExitCode::FAILURE
            }
        };
    }

    if !smoke_test {
        let _ = seed_default_config(&default_config_home());
    }

    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();

    let overrides_sig = overrides.clone();
    app.connect_activate(move |a| {
        let Some(display) = gdk::Display::default() else {
            eprintln!("ringo-terminal: no display available");
            a.quit();
            return;
        };
        let cfg = Config::load_default(&overrides);
        let theme = ThemeCoordinator::new(&display, cfg);

        // Live reload on SIGUSR2 (sent by ringo-appearance-apply when accent changes)
        {
            let theme_sig = Rc::clone(&theme);
            let disp_sig = display.clone();
            let ov = overrides_sig.clone();
            glib::unix_signal_add_local(libc::SIGUSR2, move || {
                theme_sig.reload_config_and_accent(&disp_sig, &ov);
                glib::ControlFlow::Continue
            });
        }

        let cmd = if smoke_test && command.is_none() {
            Some(vec!["/bin/sh".to_string(), "-c".to_string(), "sleep 5".to_string()])
        } else {
            command.clone()
        };

        let win = TerminalWindow::new(a, theme, working_dir.clone(), cmd, !smoke_test);
        win.window.present();
        std::mem::forget(win);

        if smoke_test {
            let app_c = a.clone();
            glib::timeout_add_local_once(Duration::from_millis(250), move || {
                app_c.quit();
            });
        }
    });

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
        assert!(validate_css(STYLE_CSS).is_ok());
    }
}
