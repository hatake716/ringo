//! CLI entrypoint for `ringo-normalize-app-icons` — generates `Ringo-Icons-Normalized`
//! fallback app icons sized to the 87.5% MacTahoe squircle standard in pure Rust.

use std::path::PathBuf;
use std::process::ExitCode;

use desktop_tools_rs::normalize_icons::{
    default_desktop_dirs, default_icon_dirs, default_output_dir,
    default_pixel_art_grid_cache_dir, default_pixel_art_output_dir_for_accent,
    default_pixel_art_primary_themes, default_pixel_art_state_file_for_accent,
    default_pixmap_dirs, default_state_file, run_normalize, run_pixel_art_with_accent,
};

const USAGE: &str = "\
usage: ringo-normalize-app-icons [OPTIONS]

options:
  --style <default|pixel-art|all> Icon generation style (default: default)
  --accent-color <#RRGGBB>     Accent color used to tint pixel-art icons
  --desktop-dirs [DIR ...]     Override desktop entry directories
  --icon-dirs [DIR ...]        Override icon theme directories
  --pixmap-dirs [DIR ...]      Override pixmap directories
  --primary-themes <CSV>       Comma-separated primary icon themes
  --output <DIR>               Output icon theme root
  --state-file <FILE>          Incremental normalization cache JSON path
  --json-stats                 Print NormalizeStats as JSON to stdout
  -h, --help                   Show help and exit";

fn take_multi_paths(args: &[String], idx: &mut usize) -> Vec<PathBuf> {
    let mut out = Vec::new();
    while *idx + 1 < args.len() && !args[*idx + 1].starts_with("--") && args[*idx + 1] != "-h" {
        *idx += 1;
        out.push(PathBuf::from(&args[*idx]));
    }
    out
}

fn take_value<'a>(flag: &str, args: &'a [String], idx: &mut usize) -> Result<&'a str, String> {
    *idx += 1;
    args.get(*idx)
        .map(|s| s.as_str())
        .ok_or_else(|| format!("{flag} requires a value"))
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ringo-normalize-app-icons: {e}");
            ExitCode::from(2)
        }
    }
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut style = "default".to_string();
    let mut accent_color = ringo_common::icon_style::DEFAULT_PIXEL_ART_ACCENT.to_string();
    let mut desktop_dirs: Option<Vec<PathBuf>> = None;
    let mut icon_dirs: Option<Vec<PathBuf>> = None;
    let mut pixmap_dirs: Option<Vec<PathBuf>> = None;
    let mut primary_themes_raw: Option<String> = None;
    let mut output: Option<PathBuf> = None;
    let mut state_file: Option<PathBuf> = None;
    let mut json_stats = false;

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "-h" || arg == "--help" {
            println!("{USAGE}");
            return Ok(());
        } else if arg == "--json-stats" {
            json_stats = true;
        } else if let Some(val) = arg.strip_prefix("--style=") {
            style = val.to_string();
        } else if arg == "--style" {
            style = take_value("--style", &args, &mut i)?.to_string();
        } else if let Some(val) = arg.strip_prefix("--accent-color=") {
            accent_color = val.to_string();
        } else if arg == "--accent-color" {
            accent_color = take_value("--accent-color", &args, &mut i)?.to_string();
        } else if arg == "--desktop-dirs" {
            desktop_dirs = Some(take_multi_paths(&args, &mut i));
        } else if arg == "--icon-dirs" {
            icon_dirs = Some(take_multi_paths(&args, &mut i));
        } else if arg == "--pixmap-dirs" {
            pixmap_dirs = Some(take_multi_paths(&args, &mut i));
        } else if let Some(val) = arg.strip_prefix("--primary-themes=") {
            primary_themes_raw = Some(val.to_string());
        } else if arg == "--primary-themes" {
            primary_themes_raw = Some(take_value("--primary-themes", &args, &mut i)?.to_string());
        } else if let Some(val) = arg.strip_prefix("--output=") {
            output = Some(PathBuf::from(val));
        } else if arg == "--output" {
            output = Some(PathBuf::from(take_value("--output", &args, &mut i)?));
        } else if let Some(val) = arg.strip_prefix("--state-file=") {
            state_file = Some(PathBuf::from(val));
        } else if arg == "--state-file" {
            state_file = Some(PathBuf::from(take_value("--state-file", &args, &mut i)?));
        } else {
            return Err(format!("unrecognized argument: {arg}\n{USAGE}"));
        }
        i += 1;
    }

    let desktop_dirs = desktop_dirs.unwrap_or_else(default_desktop_dirs);
    let icon_dirs = icon_dirs.unwrap_or_else(default_icon_dirs);
    let pixmap_dirs = pixmap_dirs.unwrap_or_else(default_pixmap_dirs);

    let parse_themes = |raw: &str| -> Vec<String> {
        raw.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect()
    };

    let stats = match style.as_str() {
        "default" => {
            let primary_themes = primary_themes_raw
                .as_deref()
                .map(parse_themes)
                .unwrap_or_else(|| parse_themes("Ringo-Icons-Base-Dark,Ringo-Icons-Base-Light"));
            let out_dir = output.unwrap_or_else(default_output_dir);
            let st_file = state_file.unwrap_or_else(default_state_file);
            run_normalize(
                &desktop_dirs,
                &icon_dirs,
                &pixmap_dirs,
                &primary_themes,
                &out_dir,
                &st_file,
            )?
        }
        "pixel-art" => {
            let primary_themes = primary_themes_raw
                .as_deref()
                .map(parse_themes)
                .unwrap_or_else(default_pixel_art_primary_themes);
            let out_dir = output
                .unwrap_or_else(|| default_pixel_art_output_dir_for_accent(&accent_color));
            let st_file = state_file
                .unwrap_or_else(|| default_pixel_art_state_file_for_accent(&accent_color));
            let grid_dir = st_file
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map(|p| p.join("pixel-art-grid-v3"))
                .unwrap_or_else(default_pixel_art_grid_cache_dir);
            run_pixel_art_with_accent(
                &desktop_dirs,
                &icon_dirs,
                &pixmap_dirs,
                &primary_themes,
                &accent_color,
                &out_dir,
                &st_file,
                &grid_dir,
            )?
        }
        "all" => {
            let norm_themes = primary_themes_raw
                .as_deref()
                .map(parse_themes)
                .unwrap_or_else(|| parse_themes("Ringo-Icons-Base-Dark,Ringo-Icons-Base-Light"));
            let _ = run_normalize(
                &desktop_dirs,
                &icon_dirs,
                &pixmap_dirs,
                &norm_themes,
                &default_output_dir(),
                &default_state_file(),
            )?;
            let px_themes = primary_themes_raw
                .as_deref()
                .map(parse_themes)
                .unwrap_or_else(default_pixel_art_primary_themes);
            run_pixel_art_with_accent(
                &desktop_dirs,
                &icon_dirs,
                &pixmap_dirs,
                &px_themes,
                &accent_color,
                &default_pixel_art_output_dir_for_accent(&accent_color),
                &default_pixel_art_state_file_for_accent(&accent_color),
                &default_pixel_art_grid_cache_dir(),
            )?
        }
        other => {
            return Err(format!(
                "invalid --style value: {other} (expected default, pixel-art, or all)\n{USAGE}"
            ));
        }
    };

    if json_stats {
        let json = serde_json::to_string(&stats)
            .map_err(|e| format!("failed to format stats: {e}"))?;
        println!("{json}");
    }

    Ok(())
}
