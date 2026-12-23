//! CLI entrypoint for `ringo-apply-helper` — native Rust runtime helper
//! invoked by `apply-ringo-desktop`.

use std::path::Path;
use std::process::ExitCode;

use desktop_tools_rs::apply_helper::{
    add_flatpak_global_fs, ensure_files_rs_mimeapps, force_flatpak_x11, merge_custom_keybindings,
};
use desktop_tools_rs::dconf_migrate::run_migrate;

const USAGE: &str = "\
使い方:
  ringo-apply-helper migrate
  ringo-apply-helper ensure-files-rs-mimeapps <mimeapps.list>
  ringo-apply-helper merge-custom-keybindings <existing-gvariant> <shortcut>...
  ringo-apply-helper add-flatpak-global-fs <overrides-file> <entry>
  ringo-apply-helper force-flatpak-x11 <overrides-file>";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }

    let res = match args[0].as_str() {
        "migrate" if args.len() == 1 => run_migrate(),
        "ensure-files-rs-mimeapps" | "ensure-finder-mimeapps" if args.len() == 2 => {
            ensure_files_rs_mimeapps(Path::new(&args[1])).map(|_| ())
        }
        "merge-custom-keybindings" if args.len() >= 2 => {
            let refs: Vec<&str> = args[2..].iter().map(|s| s.as_str()).collect();
            println!("{}", merge_custom_keybindings(&args[1], &refs));
            Ok(())
        }
        "add-flatpak-global-fs" if args.len() == 3 => {
            add_flatpak_global_fs(Path::new(&args[1]), &args[2]).map(|_| ())
        }
        "force-flatpak-x11" if args.len() == 2 => {
            force_flatpak_x11(Path::new(&args[1])).map(|_| ())
        }
        _ => {
            eprintln!("不正な引数\n{USAGE}");
            return ExitCode::from(2);
        }
    };

    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ringo-apply-helper: {e}");
            ExitCode::from(1)
        }
    }
}
