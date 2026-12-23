use desktop_tools_rs::verify;

fn print_help() {
    println!(
        "\
Usage: ringo-verify <subcommand> [args...]

Subcommands:
  gtk-palette          Run GTK palette & CSS sheet verification suite
  appearance-apply     Run ringo-appearance-apply, Kdenlive, contract, KDE & fcitx5 suite
  accent-runtime       Run 9x2 accent runtime & matugen pipeline integration suite
  accent-assets        Run generated accent assets verification suite
  gtk-source-compat    Run accent-assets-gtk compatibility suite
  normalize-app-icons  Run ringo-normalize-app-icons integration suite
  gtk4-settings-ini    Run GTK4 settings.ini X11 probe suite
  dock-panel-runtime   Run Dock/panel runtime tests in a private headless GNOME Shell"
    );
}

fn main() {
    if let Some(code) = verify::maybe_run_mock_argv0() {
        std::process::exit(code);
    }

    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first() else {
        print_help();
        std::process::exit(2);
    };

    let code = match cmd.as_str() {
        "-h" | "--help" => {
            print_help();
            0
        }
        "gtk-palette" => verify::gtk_palette::run(),
        "appearance-apply" => verify::appearance_apply::run(),
        "accent-runtime" => verify::accent_runtime::run(),
        "accent-assets" => verify::accent_assets::run(),
        "gtk-source-compat" => verify::gtk_source_compat::run(),
        "normalize-app-icons" => verify::normalize_app_icons::run(),
        "gtk4-settings-ini" => verify::gtk4_settings_ini::run(),
        "dock-panel-runtime" => verify::dock_panel_runtime::run(&args[1..]),
        other => {
            eprintln!("ringo-verify: unknown subcommand '{other}'");
            print_help();
            2
        }
    };
    std::process::exit(code);
}
