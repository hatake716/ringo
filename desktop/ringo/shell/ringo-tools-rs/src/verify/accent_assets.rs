//! Native Rust port of `desktop/ringo/ui/tests/test_accent_assets.py`.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use image::GenericImageView;

use crate::verify::{
    NATIVE_ACCENTS, RawIni, ScopedTempDir, Suite, TestOutcome, TestResult, copy_dir_deref,
    hex_to_rgb, light_rgb, native_rgb, rgb_to_hex, walk_files, wcag_contrast,
};
use crate::{vassert, vassert_eq, vassert_ne};

const MODES: &[&str] = &["light", "dark"];
const FG_LIGHT: (u8, u8, u8) = (28, 28, 30);
const FG_DARK: (u8, u8, u8) = (255, 255, 255);

fn fg_for(mode: &str) -> (u8, u8, u8) {
    if mode == "light" { FG_LIGHT } else { FG_DARK }
}

fn icon_base(mode: &str) -> &'static str {
    if mode == "light" { "WhiteSur" } else { "WhiteSur-dark" }
}

fn sem_expected(mode: &str, section: &str, key: &str) -> &'static str {
    match (mode, section, key) {
        ("light", "Colors:View", "ForegroundNegative") => "255,56,60",
        ("light", "Colors:View", "ForegroundPositive") => "52,199,89",
        ("light", "Colors:View", "ForegroundNeutral") => "255,141,40",
        ("light", "Colors:View", "ForegroundVisited") => "203,48,224",
        ("light", "Colors:Selection", "ForegroundNegative") => "255,205,206",
        ("light", "Colors:Selection", "ForegroundPositive") => "204,242,214",
        ("light", "Colors:Selection", "ForegroundNeutral") => "255,226,200",
        ("light", "Colors:Selection", "ForegroundVisited") => "240,208,248",
        ("dark", "Colors:View", "ForegroundNegative") => "255,66,69",
        ("dark", "Colors:View", "ForegroundPositive") => "48,209,88",
        ("dark", "Colors:View", "ForegroundNeutral") => "255,146,48",
        ("dark", "Colors:View", "ForegroundVisited") => "219,52,242",
        ("dark", "Colors:Selection", "ForegroundNegative") => "255,205,206",
        ("dark", "Colors:Selection", "ForegroundPositive") => "204,242,214",
        ("dark", "Colors:Selection", "ForegroundNeutral") => "255,226,200",
        ("dark", "Colors:Selection", "ForegroundVisited") => "240,208,248",
        _ => "",
    }
}

fn require_env_dir(var: &str) -> Result<PathBuf, String> {
    let val = std::env::var(var).unwrap_or_default();
    if val.is_empty() {
        return Err(format!("{var} must be explicit nonempty existing directory"));
    }
    let p = PathBuf::from(val);
    if !p.is_dir() {
        return Err(format!("{var} must be explicit nonempty existing directory"));
    }
    Ok(p)
}

fn load_manifest(root: &Path) -> Result<serde_json::Value, String> {
    let text = fs::read_to_string(root.join("manifest.json"))
        .map_err(|e| format!("read manifest.json: {e}"))?;
    let val: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("parse manifest.json: {e}"))?;
    vassert_eq!(val["version"].as_u64(), Some(1));
    Ok(val)
}

fn is_folder_hex_color(s: &str) -> Option<&'static str> {
    let b = s.as_bytes();
    if b.len() != 7 || b[0] != b'#' {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    match lower.as_str() {
        "#60c0f0" => Some("#60c0f0"),
        "#83d4fb" => Some("#83d4fb"),
        "#008ea2" => Some("#008ea2"),
        "#46a2d7" => Some("#46a2d7"),
        _ => None,
    }
}

fn has_folder_token(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 7 <= bytes.len() {
        if bytes[i] == b'#' {
            if let Ok(slice) = std::str::from_utf8(&bytes[i..i + 7]) {
                if is_folder_hex_color(slice).is_some() {
                    let after_ok = i + 7 == bytes.len() || !bytes[i + 7].is_ascii_hexdigit();
                    if after_ok {
                        return true;
                    }
                }
            }
        }
        i += 1;
    }
    false
}

fn replace_folder_tokens(text: &str, fill: (u8, u8, u8)) -> String {
    let c_main = rgb_to_hex(fill);
    let c_hi = rgb_to_hex((
        ((fill.0 as f64) * 0.78 + 255.0 * 0.22).round_ties_even() as u8,
        ((fill.1 as f64) * 0.78 + 255.0 * 0.22).round_ties_even() as u8,
        ((fill.2 as f64) * 0.78 + 255.0 * 0.22).round_ties_even() as u8,
    ));
    let c_dark = rgb_to_hex((
        ((fill.0 as f64) * 0.64).round_ties_even() as u8,
        ((fill.1 as f64) * 0.64).round_ties_even() as u8,
        ((fill.2 as f64) * 0.64).round_ties_even() as u8,
    ));
    let c_mid = rgb_to_hex((
        ((fill.0 as f64) * 0.88).round_ties_even() as u8,
        ((fill.1 as f64) * 0.88).round_ties_even() as u8,
        ((fill.2 as f64) * 0.88).round_ties_even() as u8,
    ));

    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        if i + 7 <= bytes.len() && bytes[i] == b'#' {
            if let Ok(slice) = std::str::from_utf8(&bytes[i..i + 7]) {
                let after_ok = i + 7 == bytes.len() || !bytes[i + 7].is_ascii_hexdigit();
                if after_ok {
                    if let Some(key) = is_folder_hex_color(slice) {
                        match key {
                            "#60c0f0" => out.push_str(&c_main),
                            "#83d4fb" => out.push_str(&c_hi),
                            "#008ea2" => out.push_str(&c_dark),
                            "#46a2d7" => out.push_str(&c_mid),
                            _ => unreachable!(),
                        }
                        i += 7;
                        continue;
                    }
                }
            }
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn contains_define_color(css: &str, name: &str, val: &str) -> bool {
    let mut rest = css;
    while let Some(pos) = rest.find("@define-color") {
        let after = &rest[pos + "@define-color".len()..];
        let after_ws = after.trim_start();
        if after_ws.len() == after.len() {
            rest = after;
            continue;
        }
        if let Some(after_name) = after_ws.strip_prefix(name) {
            let after_name_ws = after_name.trim_start();
            if after_name_ws.len() != after_name.len() {
                if let Some(after_val) = after_name_ws.strip_prefix(val) {
                    if after_val.trim_start().starts_with(';') {
                        return true;
                    }
                }
            }
        }
        rest = after_ws;
    }
    false
}

fn is_hex_rgba8(s: &str) -> bool {
    s.len() == 9 && s.starts_with('#') && s[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

fn gresource_extract(gr: &Path, inner: &str) -> Result<String, String> {
    let out = Command::new("gresource")
        .args(["extract"])
        .arg(gr)
        .arg(inner)
        .output()
        .map_err(|e| format!("spawn gresource: {e}"))?;
    vassert!(
        out.status.success(),
        "gresource extract {} {inner}: {}",
        gr.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn run() -> i32 {
    let root = match require_env_dir("RINGO_ACCENT_ASSETS") {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };

    let mut suite = Suite::new("accent_assets");

    suite.run("test_manifest", || -> TestResult {
        let m = load_manifest(&root)?;
        for &(a, nrgb) in NATIVE_ACCENTS {
            for &mo in MODES {
                let v = &m["accents"][a][mo];
                vassert!(v.get("gtk-theme").is_some(), "{a}/{mo} gtk-theme");
                vassert!(v.get("icon-theme").is_some(), "{a}/{mo} icon-theme");
                let cap = if mo == "light" { "Light" } else { "Dark" };
                vassert_eq!(v["icon-theme"].as_str(), Some(format!("Ringo-{cap}-{a}").as_str()));
                let fill = if mo == "light" { light_rgb(nrgb) } else { nrgb };
                vassert_eq!(hex_to_rgb(v["background"].as_str().unwrap_or(""))?, fill, "{a}/{mo} bg");
                vassert_eq!(hex_to_rgb(v["foreground"].as_str().unwrap_or(""))?, fg_for(mo), "{a}/{mo} fg");
                for k in [
                    "gtk-source",
                    "kvantum-source",
                    "fcitx-source",
                    "kde-source",
                    "qt5ct-source",
                    "qt6ct-source",
                ] {
                    let rel = v[k].as_str().unwrap_or("");
                    vassert!(!rel.is_empty() && !rel.contains(".."), "{a}/{mo}/{k}: {rel}");
                    vassert!(root.join(rel).exists(), "{a}/{mo}/{k} missing");
                }
            }
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("test_folder_icons", || -> TestResult {
        let m = load_manifest(&root)?;
        let root_source = require_env_dir("RINGO_FOLDER_ICON_SOURCE")?;
        let mut cand = Vec::new();
        for s in ["16", "22", "24", "scalable"] {
            cand.push(format!("places/{s}"));
            cand.push(format!("places@2x/{s}"));
        }
        for s in ["16", "22", "24", "32"] {
            cand.push(format!("actions/{s}"));
            cand.push(format!("actions@2x/{s}"));
        }
        let cand_set: BTreeSet<String> = cand.into_iter().collect();

        for &(a, nrgb) in NATIVE_ACCENTS {
            for &mo in MODES {
                let v = &m["accents"][a][mo];
                let cap = if mo == "light" { "Light" } else { "Dark" };
                let name = format!("Ringo-{cap}-{a}");
                let dst = root.join("icons").join(&name);
                let src = root_source.join(icon_base(mo));
                vassert_eq!(v["icon-theme"].as_str(), Some(name.as_str()));
                vassert_eq!(v["icon-source"].as_str(), Some(format!("icons/{name}").as_str()));

                let src_idx = RawIni::from_file(&src.join("index.theme"))?;
                let dst_idx = RawIni::from_file(&dst.join("index.theme"))?;
                let cache = dst.join("icon-theme.cache");
                vassert!(cache.is_file(), "{name}/icon-theme.cache missing");
                vassert!(
                    !fs::symlink_metadata(&cache)
                        .map_err(|e| format!("lstat cache: {e}"))?
                        .file_type()
                        .is_symlink(),
                    "{name}/icon-theme.cache is symlink"
                );
                vassert_eq!(dst_idx.get("Icon Theme", "Name"), Some(name.as_str()));
                let expected_inherits = format!("Ringo-Icons-Base-{cap},{}", icon_base(mo));
                vassert_eq!(dst_idx.get("Icon Theme", "Inherits"), Some(expected_inherits.as_str()));

                let mut selected = BTreeSet::new();
                if let Ok(rd) = fs::read_dir(src.join("places/scalable")) {
                    for e in rd.filter_map(|x| x.ok()) {
                        let p = e.path();
                        if p.extension().and_then(|x| x.to_str()) == Some("svg") {
                            if let Ok(txt) = fs::read_to_string(&p) {
                                if has_folder_token(&txt) {
                                    selected.insert(e.file_name().to_string_lossy().into_owned());
                                }
                            }
                        }
                    }
                }
                let has_files = |d: &str| -> bool {
                    let dd = src.join(d);
                    dd.is_dir() && selected.iter().any(|f| dd.join(f).exists())
                };
                let orig_d: Vec<&str> = src_idx
                    .get("Icon Theme", "Directories")
                    .unwrap_or("")
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect();
                let orig_sd: Vec<&str> = src_idx
                    .get("Icon Theme", "ScaledDirectories")
                    .unwrap_or("")
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect();
                let exp_dirs: Vec<String> = orig_d
                    .into_iter()
                    .filter(|d| cand_set.contains(*d) && has_files(d))
                    .map(str::to_string)
                    .collect();
                let exp_sdirs: Vec<String> = orig_sd
                    .into_iter()
                    .filter(|d| cand_set.contains(*d) && has_files(d))
                    .map(str::to_string)
                    .collect();
                let got_dirs: Vec<String> = dst_idx
                    .get("Icon Theme", "Directories")
                    .unwrap_or("")
                    .split(',')
                    .map(str::to_string)
                    .collect();
                let got_sdirs: Vec<String> = dst_idx
                    .get("Icon Theme", "ScaledDirectories")
                    .unwrap_or("")
                    .split(',')
                    .map(str::to_string)
                    .collect();
                vassert_eq!(got_dirs, exp_dirs, "{name} Directories");
                vassert_eq!(got_sdirs, exp_sdirs, "{name} ScaledDirectories");

                let mut exp_all = exp_dirs;
                exp_all.extend(exp_sdirs);
                for d in &exp_all {
                    vassert!(dst_idx.has_section(d), "{name}/{d}");
                    for key in ["Size", "Type", "Context", "Scale", "MinSize", "MaxSize"] {
                        vassert_eq!(dst_idx.get(d, key), src_idx.get(d, key), "{name}/{d}/{key}");
                    }
                    vassert!(dst.join(d).is_dir(), "{name}/{d} dir missing");
                }

                let fill = if mo == "light" { light_rgb(nrgb) } else { nrgb };
                for d in &exp_all {
                    let rd = fs::read_dir(dst.join(d))
                        .map_err(|e| format!("read_dir {name}/{d}: {e}"))?;
                    for e in rd.filter_map(|x| x.ok()) {
                        let p = e.path();
                        if p.extension().and_then(|x| x.to_str()) != Some("svg") {
                            continue;
                        }
                        let rel = p.strip_prefix(&dst).unwrap();
                        let rel_s = rel.to_string_lossy();
                        let orig = fs::read(src.join(rel))
                            .map_err(|err| format!("read src {rel_s}: {err}"))?;
                        let actual = fs::read(&p)
                            .map_err(|err| format!("read dst {rel_s}: {err}"))?;
                        let expected = if rel_s.contains("scalable") && rel_s.starts_with("places") {
                            let orig_str = String::from_utf8(orig)
                                .map_err(|err| format!("utf8 {rel_s}: {err}"))?;
                            replace_folder_tokens(&orig_str, fill).into_bytes()
                        } else {
                            orig
                        };
                        vassert_eq!(actual, expected, "{name}/{rel_s}");
                    }
                }

                for sd in ["places/scalable", "places@2x/scalable"] {
                    let count = fs::read_dir(dst.join(sd))
                        .map_err(|e| format!("read_dir {sd}: {e}"))?
                        .filter_map(|x| x.ok())
                        .filter(|x| x.path().extension().and_then(|e| e.to_str()) == Some("svg"))
                        .count();
                    vassert!(count > 100, "{name}/{sd} count={count}");
                    for f in [
                        "folder.svg",
                        "folder-documents.svg",
                        "folder-download.svg",
                        "user-home.svg",
                    ] {
                        vassert!(dst.join(sd).join(f).exists(), "{name}/{sd}/{f}");
                    }
                }
                for sd in [
                    "places/16",
                    "places/22",
                    "places/24",
                    "places@2x/16",
                    "places@2x/22",
                    "places@2x/24",
                ] {
                    vassert!(dst.join(sd).join("folder.svg").exists(), "{name}/{sd}/folder.svg");
                }
                for p in walk_files(&dst) {
                    let meta = fs::symlink_metadata(&p)
                        .map_err(|e| format!("lstat {}: {e}", p.display()))?;
                    vassert!(!meta.file_type().is_symlink(), "symlink {}", p.display());
                }
                vassert!(!dst.join("apps").exists());
                vassert!(!dst.join("places/symbolic").exists());
                vassert!(!dst.join("actions/scalable").exists());
                vassert!(!dst.join("actions@2x/scalable").exists());
                for bad in ["folder-blue.svg", "user-trash.svg", "network-server.svg"] {
                    vassert!(!dst.join("places/scalable").join(bad).exists(), "{name}/{bad}");
                    vassert!(!dst.join("places@2x/scalable").join(bad).exists(), "{name}/{bad}");
                }
            }
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("test_fcitx", || -> TestResult {
        let m = load_manifest(&root)?;
        for &(a, nrgb) in NATIVE_ACCENTS {
            for &mo in MODES {
                let v = &m["accents"][a][mo];
                let d = root.join(v["fcitx-source"].as_str().unwrap_or(""));
                let cp = RawIni::from_file(&d.join("theme.conf"))?;
                vassert_eq!(cp.get("InputPanel/Highlight", "Image"), Some("highlight.png"));
                vassert_eq!(cp.get("InputPanel/Background", "Image"), Some("panel.png"));
                vassert_eq!(cp.get("Menu/Highlight", "Image"), Some("highlight.png"));
                vassert_eq!(cp.get("Menu/Background", "Image"), Some("panel.png"));
                for sec in ["InputPanel/Highlight/Margin", "Menu/Highlight/Margin"] {
                    for k in ["Left", "Right", "Top", "Bottom"] {
                        vassert_eq!(cp.get(sec, k), Some("12"), "{a}/{mo}/{sec}/{k}");
                    }
                }
                for sec in ["InputPanel/Background/Margin", "Menu/Background/Margin"] {
                    for k in ["Left", "Right", "Top", "Bottom"] {
                        vassert_eq!(cp.get(sec, k), Some("13"), "{a}/{mo}/{sec}/{k}");
                    }
                }
                let mfg = v["foreground"].as_str().unwrap_or("");
                let mbg = v["background"].as_str().unwrap_or("");
                vassert_eq!(cp.get("InputPanel", "HighlightCandidateColor"), Some(mfg));
                vassert_eq!(cp.get("InputPanel", "HighlightColor"), Some(mfg));
                vassert_eq!(cp.get("InputPanel", "HighlightCandidateLabelColor"), Some(mfg));
                vassert_eq!(cp.get("InputPanel", "HighlightCandidateCommentColor"), Some(mfg));
                vassert_eq!(cp.get("Menu", "HighlightCandidateColor"), Some(mfg));
                vassert_eq!(cp.get("InputPanel", "HighlightBackgroundColor"), Some(mbg));
                vassert!(!cp.has_section("AccentColorField"));
                for (img_name, sz) in [
                    ("highlight.png", (40, 40)),
                    ("panel.png", (48, 48)),
                    ("prev.png", (24, 24)),
                    ("next.png", (24, 24)),
                ] {
                    let p = d.join(img_name);
                    vassert!(p.is_file(), "{a}/{mo}/{img_name} missing");
                    let im = image::open(&p).map_err(|e| format!("open {img_name}: {e}"))?;
                    vassert_eq!(im.dimensions(), sz, "{a}/{mo}/{img_name}");
                }
                let hl = image::open(d.join("highlight.png"))
                    .map_err(|e| format!("open highlight.png: {e}"))?
                    .into_rgba8();
                let fill = if mo == "light" { light_rgb(nrgb) } else { nrgb };
                let px = hl.get_pixel(hl.width() / 2, hl.height() / 2);
                vassert!(px[0].abs_diff(fill.0) <= 1, "{a}/{mo} hl r");
                vassert!(px[1].abs_diff(fill.1) <= 1, "{a}/{mo} hl g");
                vassert!(px[2].abs_diff(fill.2) <= 1, "{a}/{mo} hl b");
                vassert_eq!(px[3], 255);
                vassert_eq!(hl.get_pixel(0, 0)[3], 0);
                if mo == "light" {
                    vassert!(
                        wcag_contrast(fill, FG_LIGHT) >= 4.5,
                        "{a} light contrast below 4.5"
                    );
                }
            }
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("test_qt_kde", || -> TestResult {
        let m = load_manifest(&root)?;
        for &(a, nrgb) in NATIVE_ACCENTS {
            for &mo in MODES {
                let v = &m["accents"][a][mo];
                let fill = if mo == "light" { light_rgb(nrgb) } else { nrgb };
                let fg = fg_for(mo);
                let fill_hex = format!("{:02x}{:02x}{:02x}", fill.0, fill.1, fill.2);
                let fg_hex = format!("{:02x}{:02x}{:02x}", fg.0, fg.1, fg.2);
                for qk in ["qt5ct-source", "qt6ct-source"] {
                    let cp = RawIni::from_file(&root.join(v[qk].as_str().unwrap_or("")))?;
                    let slots = if qk.contains("5ct") { 21 } else { 22 };
                    for sec in ["active_colors", "inactive_colors", "disabled_colors"] {
                        let arr: Vec<&str> = cp
                            .get("ColorScheme", sec)
                            .unwrap_or("")
                            .split(',')
                            .map(str::trim)
                            .collect();
                        vassert_eq!(arr.len(), slots, "{a}/{mo}/{qk}/{sec}");
                        for c in &arr {
                            vassert!(is_hex_rgba8(c), "bad color {c}");
                        }
                        vassert_eq!(arr[12][3..].to_ascii_lowercase(), fill_hex);
                        vassert_eq!(arr[13][3..].to_ascii_lowercase(), fg_hex);
                        if slots == 22 {
                            vassert_eq!(arr[21][3..].to_ascii_lowercase(), fill_hex);
                        }
                    }
                }
                let kcp = RawIni::from_file(&root.join(v["kde-source"].as_str().unwrap_or("")))?;
                for sec in ["Colors:View", "Colors:Selection"] {
                    for k in [
                        "ForegroundNegative",
                        "ForegroundPositive",
                        "ForegroundNeutral",
                        "ForegroundVisited",
                    ] {
                        vassert_eq!(
                            kcp.get(sec, k),
                            Some(sem_expected(mo, sec, k)),
                            "{a}/{mo}/{sec}/{k}"
                        );
                    }
                }
                vassert_eq!(
                    kcp.get("Colors:Selection", "BackgroundNormal"),
                    Some(format!("{},{},{}", fill.0, fill.1, fill.2).as_str())
                );
                vassert_eq!(
                    kcp.get("Colors:Selection", "ForegroundNormal"),
                    Some(format!("{},{},{}", fg.0, fg.1, fg.2).as_str())
                );
            }
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("test_gtk", || -> TestResult {
        let m = load_manifest(&root)?;
        let gtk_themes = require_env_dir("RINGO_ACCENT_GTK_THEMES")?;
        for &(a, nrgb) in NATIVE_ACCENTS {
            for &mo in MODES {
                let v = &m["accents"][a][mo];
                let td = root.join(v["gtk-source"].as_str().unwrap_or(""));
                let base = if mo == "light" { "Ringo-Light" } else { "Ringo-Dark" };
                let src = gtk_themes.join(base);
                vassert!(src.is_dir());
                for f in [
                    "gtk-3.0/gtk.css",
                    "gtk-3.0/gtk-dark.css",
                    "gtk-4.0/gtk.css",
                    "gtk-4.0/gtk-dark.css",
                    "gtk-3.0/gtk.gresource",
                    "gtk-4.0/gtk.gresource",
                ] {
                    vassert!(td.join(f).exists(), "{a}/{mo}/{f}");
                }
                let c3 = fs::read_to_string(td.join("gtk-3.0/gtk.css")).map_err(|e| e.to_string())?;
                let c3d = fs::read_to_string(td.join("gtk-3.0/gtk-dark.css")).map_err(|e| e.to_string())?;
                vassert_eq!(c3, c3d, "{a}/{mo} gtk3 css==dark");
                let fill = if mo == "light" { light_rgb(nrgb) } else { nrgb };
                let fg = fg_for(mo);
                let fh = rgb_to_hex(fill);
                let fhg = rgb_to_hex(fg);
                for nm in ["liquid_accent", "liquid_selected", "liquid_view_selected"] {
                    vassert!(contains_define_color(&c3, nm, &fh), "{a}/{mo} {nm}");
                }
                vassert!(contains_define_color(&c3, "liquid_accent_fg", &fhg));
                let c4 = fs::read_to_string(td.join("gtk-4.0/gtk.css")).map_err(|e| e.to_string())?;
                vassert!(c4.contains("@accent_bg_color"));
                vassert!(c4.contains("--accent-bg-color:") || c4.contains("--accent-bg-color :"));
                vassert!(c4.contains("@accent_bg_color"));
                let c4d = fs::read_to_string(td.join("gtk-4.0/gtk-dark.css")).map_err(|e| e.to_string())?;
                vassert_eq!(c4, c4d, "{a}/{mo} gtk4 css==dark");
                let nh = rgb_to_hex(nrgb);
                vassert!(c4.contains(&format!("@define-color accent_bg_color {nh}")));
                vassert!(c3.contains(&format!("@define-color accent_bg_color {fh}")));
                vassert!(c3.contains(&format!("@define-color accent_fg_color {fhg}")));
                vassert!(c4.contains("@define-color accent_fg_color #ffffff"));
                let gtk2_src = src.join("gtk-2.0");
                let gtk2_out = td.join("gtk-2.0");
                if gtk2_src.exists() {
                    vassert!(gtk2_out.exists(), "{a}/{mo} GTK2 output missing");
                    let g2 = fs::read_to_string(gtk2_out.join("gtkrc")).map_err(|e| e.to_string())?;
                    vassert!(g2.contains(&format!("selected_bg_color: {fh}")));
                    vassert!(g2.contains(&format!("selected_fg_color: {fhg}")));
                } else {
                    vassert!(!gtk2_out.exists(), "{a}/{mo} GTK2 output unexpected");
                }
                let gname = v["gtk-theme"].as_str().unwrap_or("");
                let idx_txt = fs::read_to_string(td.join("index.theme")).map_err(|e| e.to_string())?;
                vassert!(idx_txt.contains(gname));
                let idx = RawIni::parse(&idx_txt);
                vassert_eq!(idx.get("X-GNOME-Metatheme", "GtkTheme"), Some(gname));
            }
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("test_gresource_portability", || -> TestResult {
        let m = load_manifest(&root)?;
        for a in ["purple", "yellow"] {
            let v = &m["accents"][a]["light"];
            let td = root.join(v["gtk-source"].as_str().unwrap_or(""));
            let gname = v["gtk-theme"].as_str().unwrap_or("");
            let tmp = ScopedTempDir::new("accent-gresource-")?;
            let dst = tmp.path().join("themes").join(gname);
            copy_dir_deref(&td, &dst)?;
            for f in walk_files(&dst) {
                if f.extension().and_then(|e| e.to_str()) == Some("css") {
                    let txt = fs::read_to_string(&f).map_err(|e| e.to_string())?;
                    vassert!(!txt.contains("/nix/store"), "abs path in {}", f.display());
                }
            }
            for gr_rel in ["gtk-3.0/gtk.gresource", "gtk-4.0/gtk.gresource"] {
                let gr = dst.join(gr_rel);
                vassert!(gr.is_file(), "{a} {gr_rel} missing");
                let list_out = Command::new("gresource")
                    .args(["list"])
                    .arg(&gr)
                    .output()
                    .map_err(|e| format!("spawn gresource: {e}"))?;
                vassert!(list_out.status.success());
                vassert!(String::from_utf8_lossy(&list_out.stdout).contains("/org/gnome/theme/gtk.css"));
                let extracted = gresource_extract(&gr, "/org/gnome/theme/gtk.css")?;
                vassert!(!extracted.trim().is_empty());
                vassert!(extracted.contains("label.separator"));
                let lower = extracted.to_ascii_lowercase();
                vassert!(lower.contains("#242424"));
                vassert!(lower.contains("#ed5f5d"));
            }
            let c3 = fs::read_to_string(dst.join("gtk-3.0/gtk.css")).map_err(|e| e.to_string())?;
            let c4 = fs::read_to_string(dst.join("gtk-4.0/gtk.css")).map_err(|e| e.to_string())?;
            vassert_ne!(c3, c4);
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("test_glyph", || -> TestResult {
        let m = load_manifest(&root)?;
        for a in ["purple", "yellow"] {
            let v = &m["accents"][a]["light"];
            let kv_dir = root.join(v["kvantum-source"].as_str().unwrap_or(""));
            let kv_name = v["kvantum"].as_str().unwrap_or("");
            let sv = kv_dir.join(format!("{kv_name}.svg"));
            vassert!(sv.is_file(), "{a} kvantum svg missing: {}", sv.display());
            let xml = fs::read_to_string(&sv).map_err(|e| e.to_string())?;
            let doc = roxmltree::Document::parse(&xml)
                .map_err(|e| format!("parse svg {}: {e}", sv.display()))?;
            for (gid, cid) in [
                ("checkbox-checked-normal", "rect3977-39-90"),
                ("checkbox-tristate-normal", "rect3979-7-3-4"),
                ("radio-checked-normal", "use15101-5-7-55"),
            ] {
                let grp = doc
                    .descendants()
                    .find(|n| n.attribute("id") == Some(gid))
                    .ok_or_else(|| format!("{a} {gid} missing"))?;
                let child = doc
                    .descendants()
                    .find(|n| n.attribute("id") == Some(cid))
                    .ok_or_else(|| format!("{a} {gid} child {cid} missing"))?;
                let found = grp.descendants().any(|el| {
                    let st = el.attribute("style").unwrap_or("").to_ascii_lowercase();
                    let fa = el.attribute("fill").unwrap_or("").to_ascii_lowercase();
                    st.contains("1c1c1e") || fa.contains("1c1c1e")
                });
                vassert!(found, "{a}/{gid} no fg fill/style");
                let st = child
                    .attribute("style")
                    .or_else(|| child.attribute("fill"))
                    .unwrap_or("")
                    .to_ascii_lowercase();
                vassert!(!st.contains("#ffffff"), "{a}/{cid} white glyph remains");
            }
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("test_fcitx_native_parser", || -> TestResult {
        let probe = std::env::var("RINGO_FCITX_THEME_PROBE").unwrap_or_default();
        vassert!(!probe.is_empty() && Path::new(&probe).is_file(), "RINGO_FCITX_THEME_PROBE missing");
        let m = load_manifest(&root)?;
        for &(a, _) in NATIVE_ACCENTS {
            for &mo in MODES {
                let v = &m["accents"][a][mo];
                let d = root.join(v["fcitx-source"].as_str().unwrap_or(""));
                let bg = v["background"].as_str().unwrap_or("");
                let fg = v["foreground"].as_str().unwrap_or("");
                let out = Command::new(&probe)
                    .arg(&d)
                    .args([bg, fg, mo])
                    .output()
                    .map_err(|e| format!("spawn probe: {e}"))?;
                vassert!(
                    out.status.success(),
                    "native parser {a}/{mo}: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
            }
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("test_fcitx_native_parser_fault_regression", || -> TestResult {
        let probe = std::env::var("RINGO_FCITX_THEME_PROBE").unwrap_or_default();
        vassert!(!probe.is_empty() && Path::new(&probe).is_file(), "RINGO_FCITX_THEME_PROBE missing");
        let m = load_manifest(&root)?;
        let v = &m["accents"]["blue"]["light"];
        let d = root.join(v["fcitx-source"].as_str().unwrap_or(""));
        let bg = v["background"].as_str().unwrap_or("");
        let fg = v["foreground"].as_str().unwrap_or("");
        let tmp = ScopedTempDir::new("fcitx-fault-")?;
        let tdir = tmp.path().join(d.file_name().unwrap());
        fs::create_dir_all(&tdir).map_err(|e| e.to_string())?;
        let txt = fs::read_to_string(d.join("theme.conf")).map_err(|e| e.to_string())?;
        let broken = txt.replacen("Image=", "Image = ", 1);
        vassert_ne!(broken, txt, "no Image= found to corrupt");
        fs::write(tdir.join("theme.conf"), broken).map_err(|e| e.to_string())?;
        let out = Command::new(&probe)
            .arg(&tdir)
            .args([bg, fg, "light"])
            .output()
            .map_err(|e| format!("spawn probe: {e}"))?;
        vassert!(!out.status.success(), "fault regression must reject 'Image = '");
        let stderr = String::from_utf8_lossy(&out.stderr);
        vassert!(stderr.contains("Image"), "stderr should mention Image: {stderr}");
        Ok(TestOutcome::Pass)
    });

    suite.run("test_nonaccent_preservation", || -> TestResult {
        let m = load_manifest(&root)?;
        for a in ["purple", "yellow"] {
            let v = &m["accents"][a]["light"];
            let td = root.join(v["gtk-source"].as_str().unwrap_or(""));
            let inner = gresource_extract(&td.join("gtk-3.0/gtk.gresource"), "/org/gnome/theme/gtk.css")?;
            let lower = inner.to_ascii_lowercase();
            let sep_ok = lower.split("label.separator").skip(1).any(|after| {
                let body = after.split('}').next().unwrap_or("");
                body.contains("#242424")
            });
            vassert!(sep_ok, "{a} label.separator neutral lost in gresource");
            vassert!(lower.contains("#ed5f5d"), "{a} error color lost in gresource");
            let compact: String = lower.chars().filter(|c| !c.is_whitespace()).collect();
            vassert!(
                compact.contains("rgba(36,36,36,0.45)") || compact.contains("rgba(36,36,36,.45)"),
                "{a} disabled lost in gresource"
            );
        }
        Ok(TestOutcome::Pass)
    });

    suite.finish()
}
