//! CLI entrypoint for `ringo-build-tool` — unified Rust build-time helpers
//! for Ringo desktop, GNOME 51 fork patching, themes, and extensions.

use std::path::PathBuf;
use std::process::ExitCode;

use desktop_tools_rs::accent_assets::{run_accent_assets, run_accent_assets_gtk, AccentArgs};
use desktop_tools_rs::app_store_icons::generate_app_store_icons;
use desktop_tools_rs::audit_core::run_audit_core;
use desktop_tools_rs::codex_catalog::run_codex_catalog_stdin;
use desktop_tools_rs::dconf_check::check_dconf_ini;
use desktop_tools_rs::gtk_palette::{check_sheet, run_gtk3_split};
use desktop_tools_rs::pulsar_build::{
    export_tint_keys, import_gschema_preset, localize_metadata_file,
};
use desktop_tools_rs::symbolic_logo::{check_logo, convert_logo};
use desktop_tools_rs::symbolize::{compare_symbol, convert_symbol};

const USAGE: &str = "\
使い方:
  ringo-build-tool localize-metadata <metadata.json>
  ringo-build-tool import-gschema-preset <preset-ini> <schemas-dir>
  ringo-build-tool export-tint-keys <model.js> [--suffix <name>] [--schema <gschema.xml>] [--output <path>]
  ringo-build-tool check-dconf-ini <system-settings-src-dir> <ringo-desktop.ini>
  ringo-build-tool gtk-palette check <sheet.css>...
  ringo-build-tool gtk-palette gtk3 <src.css> <user.css> <light.css> <dark.css> <fallback.css>
  ringo-build-tool symbolic-logo convert|check <src.svg> <dst.svg>
  ringo-build-tool symbolize convert|compare <src.svg> <dst.svg>
  ringo-build-tool app-store-icons <out-dir>
  ringo-build-tool accent-assets --gtk-themes <dir> --kvantum <dir> --fcitx-light <dir> --fcitx-dark <dir> --kde-light <file> --kde-dark <file> --icons <dir> --output <dir>
  ringo-build-tool accent-assets-gtk <gtk-themes-dir> <out-root> <accent> <mode>
  ringo-build-tool audit-core <repo-root> [--json]
  ringo-build-tool codex-catalog";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }

    let res = match args[0].as_str() {
        "localize-metadata" => {
            if args.len() != 2 {
                eprintln!("localize-metadata: metadata.json のパスが必要です\n{USAGE}");
                return ExitCode::from(2);
            }
            localize_metadata_file(PathBuf::from(&args[1]).as_path())
        }
        "import-gschema-preset" => {
            if args.len() != 3 {
                eprintln!("import-gschema-preset: <preset-ini> <schemas-dir> が必要です\n{USAGE}");
                return ExitCode::from(2);
            }
            import_gschema_preset(
                PathBuf::from(&args[1]).as_path(),
                PathBuf::from(&args[2]).as_path(),
            )
            .map(|_| ())
        }
        "export-tint-keys" => run_export_tint_keys(&args[1..]),
        "check-dconf-ini" => {
            if args.len() != 3 {
                eprintln!("check-dconf-ini: <system-settings-src-dir> <ini> が必要です\n{USAGE}");
                return ExitCode::from(2);
            }
            check_dconf_ini(
                PathBuf::from(&args[1]).as_path(),
                PathBuf::from(&args[2]).as_path(),
            )
        }
        "gtk-palette" => run_gtk_palette(&args[1..]),
        "symbolic-logo" => {
            if args.len() != 4 {
                eprintln!("symbolic-logo: convert|check <src> <dst> が必要です\n{USAGE}");
                return ExitCode::from(2);
            }
            let src = PathBuf::from(&args[2]);
            let dst = PathBuf::from(&args[3]);
            match args[1].as_str() {
                "convert" => convert_logo(&src, &dst),
                "check" => check_logo(&src, &dst),
                other => return bad_arg(&format!("symbolic-logo: 不明な操作 {other}")),
            }
        }
        "symbolize" => {
            if args.len() != 4 {
                eprintln!("symbolize: convert|compare <src> <dst> が必要です\n{USAGE}");
                return ExitCode::from(2);
            }
            let src = PathBuf::from(&args[2]);
            let dst = PathBuf::from(&args[3]);
            match args[1].as_str() {
                "convert" => convert_symbol(&src, &dst),
                "compare" => compare_symbol(&src, &dst),
                other => return bad_arg(&format!("symbolize: 不明な操作 {other}")),
            }
        }
        "app-store-icons" => {
            if args.len() != 2 {
                eprintln!("app-store-icons: <out-dir> が必要です\n{USAGE}");
                return ExitCode::from(2);
            }
            generate_app_store_icons(PathBuf::from(&args[1]).as_path()).map(|_| ())
        }
        "accent-assets" => run_accent_assets_cli(&args[1..]),
        "accent-assets-gtk" => {
            if args.len() != 5 {
                eprintln!("accent-assets-gtk: <gtk-themes> <out-root> <accent> <mode> が必要です\n{USAGE}");
                return ExitCode::from(2);
            }
            run_accent_assets_gtk(
                PathBuf::from(&args[1]).as_path(),
                PathBuf::from(&args[2]).as_path(),
                &args[3],
                &args[4],
            )
            .map(|variant| println!("{variant}"))
        }
        "audit-core" => {
            let mut root: Option<PathBuf> = None;
            let mut json_output = false;
            for arg in &args[1..] {
                match arg.as_str() {
                    "--json" => json_output = true,
                    val if !val.starts_with('-') && root.is_none() => {
                        root = Some(PathBuf::from(val));
                    }
                    other => return bad_arg(&format!("audit-core: 不明な引数 {other}")),
                }
            }
            let Some(repo_root) = root else {
                return bad_arg("audit-core: <repo-root> が必要です");
            };
            run_audit_core(&repo_root, json_output)
        }
        "codex-catalog" => run_codex_catalog_stdin(),
        other => {
            eprintln!("不明なサブコマンド: {other}\n{USAGE}");
            return ExitCode::from(2);
        }
    };

    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ringo-build-tool: {e}");
            ExitCode::from(1)
        }
    }
}

fn bad_arg(msg: &str) -> ExitCode {
    eprintln!("{msg}\n{USAGE}");
    ExitCode::from(2)
}

fn run_gtk_palette(rest: &[String]) -> Result<(), String> {
    if rest.is_empty() {
        return Err(format!("gtk-palette: check または gtk3 が必要です\n{USAGE}"));
    }
    match rest[0].as_str() {
        "check" if rest.len() >= 2 => {
            for p in &rest[1..] {
                check_sheet(PathBuf::from(p).as_path())?;
            }
            Ok(())
        }
        "gtk3" if rest.len() == 6 => run_gtk3_split(
            PathBuf::from(&rest[1]).as_path(),
            PathBuf::from(&rest[2]).as_path(),
            PathBuf::from(&rest[3]).as_path(),
            PathBuf::from(&rest[4]).as_path(),
            PathBuf::from(&rest[5]).as_path(),
        ),
        _ => Err(format!("gtk-palette: 引数が不正です\n{USAGE}")),
    }
}

fn run_accent_assets_cli(rest: &[String]) -> Result<(), String> {
    let mut gtk_themes = None;
    let mut kvantum = None;
    let mut fcitx_light = None;
    let mut fcitx_dark = None;
    let mut kde_light = None;
    let mut kde_dark = None;
    let mut icons = None;
    let mut output = None;

    let mut i = 0;
    while i < rest.len() {
        let flag = rest[i].as_str();
        let mut next = || {
            i += 1;
            rest.get(i)
                .map(PathBuf::from)
                .ok_or_else(|| format!("{flag} には値が必要です"))
        };
        match flag {
            "--gtk-themes" => gtk_themes = Some(next()?),
            "--kvantum" => kvantum = Some(next()?),
            "--fcitx-light" => fcitx_light = Some(next()?),
            "--fcitx-dark" => fcitx_dark = Some(next()?),
            "--kde-light" => kde_light = Some(next()?),
            "--kde-dark" => kde_dark = Some(next()?),
            "--icons" => icons = Some(next()?),
            "--output" => output = Some(next()?),
            other => return Err(format!("accent-assets: 不明な引数 {other}")),
        }
        i += 1;
    }

    let args = AccentArgs {
        gtk_themes: gtk_themes.ok_or("--gtk-themes が必要です")?,
        kvantum: kvantum.ok_or("--kvantum が必要です")?,
        fcitx_light: fcitx_light.ok_or("--fcitx-light が必要です")?,
        fcitx_dark: fcitx_dark.ok_or("--fcitx-dark が必要です")?,
        kde_light: kde_light.ok_or("--kde-light が必要です")?,
        kde_dark: kde_dark.ok_or("--kde-dark が必要です")?,
        icons: icons.ok_or("--icons が必要です")?,
        output: output.ok_or("--output が必要です")?,
    };
    run_accent_assets(&args)
}

fn run_export_tint_keys(rest: &[String]) -> Result<(), String> {
    if rest.is_empty() {
        return Err(format!("model.js のパスが必要です\n{USAGE}"));
    }
    let mut model_js: Option<PathBuf> = None;
    let mut suffix = "tint-strength".to_string();
    let mut schema: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;

    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            "--suffix" => {
                i += 1;
                suffix = rest
                    .get(i)
                    .ok_or_else(|| "--suffix には値が必要です".to_string())?
                    .clone();
            }
            "--schema" => {
                i += 1;
                schema = Some(PathBuf::from(
                    rest.get(i)
                        .ok_or_else(|| "--schema にはパスが必要です".to_string())?,
                ));
            }
            "--output" => {
                i += 1;
                output = Some(PathBuf::from(
                    rest.get(i)
                        .ok_or_else(|| "--output にはパスが必要です".to_string())?,
                ));
            }
            val if !val.starts_with('-') && model_js.is_none() => {
                model_js = Some(PathBuf::from(val));
            }
            other => return Err(format!("不正な引数: {other}\n{USAGE}")),
        }
        i += 1;
    }

    let model_path = model_js.ok_or_else(|| format!("model.js のパスが必要です\n{USAGE}"))?;
    let keys = export_tint_keys(&model_path, &suffix, schema.as_deref(), output.as_deref())?;
    if output.is_none() {
        for key in keys {
            println!("{key}");
        }
    }
    Ok(())
}
