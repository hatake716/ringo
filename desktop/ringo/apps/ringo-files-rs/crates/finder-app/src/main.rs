use std::cell::{Cell, RefCell};
use std::process::ExitCode;
use std::rc::Rc;

use adw::prelude::*;
use finder_app::cli::{self, CliOptions};
use finder_app::glass;
use finder_app::menus;
use finder_app::window::{self, FinderWindow};

fn is_remote_non_trash_uri(target: &str) -> bool {
    !target.starts_with("trash:") && finder_model::is_non_native_uri(target)
}

fn resolve_already_mounted_targets(targets: &[String]) -> Vec<String> {
    targets
        .iter()
        .map(|t| {
            if is_remote_non_trash_uri(t) {
                if let Some(path) = gio::File::for_uri(t).path() {
                    return path.to_string_lossy().into_owned();
                }
            }
            t.clone()
        })
        .collect()
}

fn parse_command_line_args(cmd: &gio::ApplicationCommandLine) -> Result<CliOptions, String> {
    let args: Vec<String> = cmd
        .arguments()
        .into_iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    if args.is_empty() {
        Ok(CliOptions::default())
    } else {
        cli::parse_args(args)
    }
}

fn main() -> ExitCode {
    let opts = match cli::parse_args(std::env::args()) {
        Ok(opts) => opts,
        Err(err) => {
            eprintln!("files-rs: {err}");
            return ExitCode::from(2);
        }
    };

    if opts.show_help {
        println!("{}", cli::help_text());
        return ExitCode::SUCCESS;
    }
    if opts.show_version {
        println!("files-rs {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    if opts.check_only {
        return match cli::run_check() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("files-rs check failed: {e}");
                ExitCode::FAILURE
            }
        };
    }

    if opts.file_chooser_portal {
        return finder_app::portal::run_portal();
    }
    if opts.file_manager_dbus {
        return finder_app::filemanager1::run_file_manager_dbus();
    }

    let mut opts = opts;
    if !opts.smoke_test && !opts.is_picker() {
        opts.targets = resolve_already_mounted_targets(&opts.targets);
    }

    let mut flags = gio::ApplicationFlags::HANDLES_COMMAND_LINE;
    if opts.is_picker() || opts.smoke_test {
        flags |= gio::ApplicationFlags::NON_UNIQUE;
    }

    let app = adw::Application::builder()
        .application_id(finder_model::APP_ID)
        .flags(flags)
        .build();

    let exit_code = Rc::new(Cell::new(if opts.is_picker() || opts.smoke_test {
        1u8
    } else {
        0u8
    }));
    let active_windows: Rc<RefCell<Vec<Rc<FinderWindow>>>> = Rc::new(RefCell::new(Vec::new()));

    app.connect_startup(|application| {
        gtk::Window::set_default_icon_name(finder_model::APP_ID);
        if let Some(display) = gdk::Display::default() {
            glass::apply_glass_css(&display);
        }
        application.set_menubar(Some(&menus::build_app_menubar()));
        menus::install_app_accels(application);

        let quit_action = gio::SimpleAction::new("quit", None);
        let app_weak = application.downgrade();
        quit_action.connect_activate(move |_, _| {
            if let Some(a) = app_weak.upgrade() {
                a.quit();
            }
        });
        application.add_action(&quit_action);
    });

    let exit_cmd = Rc::clone(&exit_code);
    let windows_cmd = Rc::clone(&active_windows);
    app.connect_command_line(move |application, cmd| {
        let cmd_opts = match parse_command_line_args(cmd) {
            Ok(parsed) => parsed,
            Err(err) => {
                eprintln!("files-rs: {err}");
                cmd.set_exit_status(2);
                return 2;
            }
        };

        if cmd_opts.smoke_test {
            window::run_smoke_test(application, Rc::clone(&exit_cmd));
            return 0;
        }

        let mut cmd_opts = cmd_opts;
        if !cmd_opts.is_picker() {
            cmd_opts.targets = resolve_already_mounted_targets(&cmd_opts.targets);
        }

        // Reuse an existing window for normal browsing when appropriate
        if !cmd_opts.is_picker()
            && !cmd_opts.new_window
            && cmd_opts.properties_path.is_none()
        {
            let prefs = finder_model::FinderPrefs::load();
            if prefs.open_folders_in_tabs {
                if let Some(existing) = windows_cmd.borrow().last().cloned() {
                    let mut targets = cmd_opts.targets.clone();
                    if let Some(ref dir) = cmd_opts.directory {
                        targets.insert(0, dir.to_string_lossy().into_owned());
                    }
                    if !targets.is_empty() || cmd_opts.select_path.is_some() {
                        existing.open_paths_in_tabs(targets, cmd_opts.select_path.clone());
                    }
                    existing.present();
                    return 0;
                }
            }
        }

        let win = Rc::new(FinderWindow::new(
            application,
            &cmd_opts,
            Rc::clone(&exit_cmd),
        ));
        let win_weak = Rc::downgrade(&win);
        let list_ref = Rc::clone(&windows_cmd);
        win.widget().connect_close_request(move |_| {
            if let Some(target) = win_weak.upgrade() {
                list_ref
                    .borrow_mut()
                    .retain(|item| !Rc::ptr_eq(item, &target));
            }
            glib::Propagation::Proceed
        });
        windows_cmd.borrow_mut().push(Rc::clone(&win));
        win.present();

        0
    });

    let app_exit = app.run();
    if opts.is_picker() || opts.smoke_test {
        ExitCode::from(exit_code.get())
    } else {
        ExitCode::from(app_exit.value() as u8)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_uri_check_ignores_local_paths_and_trash() {
        assert!(!is_remote_non_trash_uri("/tmp"));
        assert!(!is_remote_non_trash_uri("file:///home/takeshi"));
        assert!(!is_remote_non_trash_uri("trash:///"));
        assert!(!is_remote_non_trash_uri("trash:"));
        assert!(!is_remote_non_trash_uri("trash:///subdir/file.txt"));
        assert!(is_remote_non_trash_uri("sftp://server/share"));
        assert!(is_remote_non_trash_uri("smb://nas.local/media"));
    }
}
