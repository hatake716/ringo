//! Native Rust port of `desktop/ringo/ui/tests/test_accent_runtime.py`.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use image::{ImageFormat, Rgb, RgbImage};

use crate::verify::{
    NATIVE_ACCENTS, RawIni, ScopedTempDir, Suite, TestOutcome, TestResult, file_uri, find_binary,
    light_rgb, link_mock_bins, native_rgb, rgb_to_hex, walk_files, which, write_file_mkdir,
};
use crate::{vassert, vassert_eq, vskip};

const MODES: &[&str] = &["light", "dark"];
const FG_LIGHT: (u8, u8, u8) = (28, 28, 30);
const FG_DARK: (u8, u8, u8) = (255, 255, 255);

fn gtk_name(native: &str, mode: &str) -> String {
    let cap = if mode == "light" { "Light" } else { "Dark" };
    format!("Ringo-{cap}-{native}")
}

fn accent_variant_name(native: &str, mode: &str) -> String {
    let prefix = if mode == "light" {
        "RingoAccentLight"
    } else {
        "RingoAccentDark"
    };
    format!("{prefix}-{native}")
}

fn manifest_entry(asset_root: &Path, native: &str, mode: &str) -> Result<serde_json::Value, String> {
    let txt = fs::read_to_string(asset_root.join("manifest.json"))
        .map_err(|e| format!("read manifest.json: {e}"))?;
    let m: serde_json::Value = serde_json::from_str(&txt).map_err(|e| e.to_string())?;
    vassert_eq!(m["version"].as_u64(), Some(1));
    Ok(m["accents"][native][mode].clone())
}

fn snapshot_light(home: &Path) -> BTreeMap<String, (Vec<u8>, (i64, i64))> {
    let bases = [
        home.join(".config"),
        home.join(".local/share"),
        home.join(".local/state"),
        home.join(".var/app/org.example.Probe/config"),
        home.join(".var/app/org.example.Probe/data"),
    ];
    let mut snap = BTreeMap::new();
    for base in bases {
        if !base.exists() {
            continue;
        }
        for p in walk_files(&base) {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.contains("runtimeLock") {
                continue;
            }
            if let Ok(meta) = fs::metadata(&p) {
                if meta.is_file() {
                    if let Ok(bytes) = fs::read(&p) {
                        snap.insert(
                            p.to_string_lossy().into_owned(),
                            (bytes, (meta.mtime(), meta.mtime_nsec())),
                        );
                    }
                }
            }
        }
    }
    snap
}

struct RtBox {
    binary: PathBuf,
    asset_root: PathBuf,
    _td: ScopedTempDir,
    home: PathBuf,
    xdg_config: PathBuf,
    xdg_data: PathBuf,
    xdg_state: PathBuf,
    xdg_runtime: PathBuf,
    flatpak_cfg: PathBuf,
    fakebin: PathBuf,
    log: PathBuf,
    icon_file: PathBuf,
}

impl RtBox {
    fn new(binary: &Path, asset_root: &Path) -> Result<Self, String> {
        let td = ScopedTempDir::new("accent-runtime-")?;
        let home = td.path().to_path_buf();
        let xdg_config = home.join(".config");
        let xdg_data = home.join(".local/share");
        let xdg_state = home.join(".local/state");
        let xdg_runtime = home.join("run");
        let flatpak_cfg = home.join(".var/app/org.example.Probe/config");
        let fakebin = home.join("bin");
        let log = home.join("log.jsonl");
        let icon_file = home.join("icon-state");
        for d in [
            &xdg_config,
            &xdg_data,
            &xdg_state,
            &xdg_runtime,
            &flatpak_cfg,
            &fakebin,
        ] {
            fs::create_dir_all(d).map_err(|e| format!("mkdir {}: {e}", d.display()))?;
        }
        link_mock_bins(&fakebin)?;
        let bx = Self {
            binary: binary.to_path_buf(),
            asset_root: asset_root.to_path_buf(),
            _td: td,
            home,
            xdg_config,
            xdg_data,
            xdg_state,
            xdg_runtime,
            flatpak_cfg,
            fakebin,
            log,
            icon_file,
        };
        bx.seed_configs()?;
        Ok(bx)
    }

    fn seed_configs(&self) -> Result<(), String> {
        for root in [&self.xdg_config, &self.flatpak_cfg] {
            write_file_mkdir(
                &root.join("gtk-3.0/settings.ini"),
                b"[Settings]\r\ngtk-theme-name=OldTheme\r\ngtk-font-name=CustomFont 13\r\n; comment\r\n",
            )?;
            write_file_mkdir(
                &root.join("gtk-4.0/settings.ini"),
                b"[Settings]\r\ngtk-theme-name=OldTheme\r\ngtk-font-name=CustomFont 13\r\n; comment\r\n",
            )?;
            write_file_mkdir(
                &root.join("Kvantum/kvantum.kvconfig"),
                b"[General]\ntheme=RingoDark\n; comment\nunrelatedkey=val\n",
            )?;
            write_file_mkdir(
                &root.join("qt5ct/qt5ct.conf"),
                b"[Appearance]\nicon_theme=CustomDarkIcons\nstyle=kvantum\n[Fonts]\ngeneral=keepfont\n[WindowGeometry]\nsaved=keepgeometry\n; comment\n",
            )?;
            write_file_mkdir(
                &root.join("qt6ct/qt6ct.conf"),
                b"[Appearance]\nicon_theme=CustomDarkIcons\nstyle=kvantum\n[Fonts]\ngeneral=keepfont\n[WindowGeometry]\nsaved=keepgeometry\n; comment\n",
            )?;
            write_file_mkdir(
                &root.join("fcitx5/conf/classicui.conf"),
                b"Font=CustomFont 13\nVertical Candidate List=True\nTheme=ringo-glass\nUseAccentColor=True\n; comment\n",
            )?;
            write_file_mkdir(
                &root.join("kdeglobals"),
                b"[General]\nColorScheme=CustomDark\n[Icons]\nTheme=CustomDarkIcons\n[Colors:Window]\nBackgroundNormal=17,23,31\n[Colors:Selection]\nBackgroundNormal=1,2,3\n; unknownkey\n",
            )?;
        }
        write_file_mkdir(
            &self.xdg_config.join("kdenliverc"),
            b"[version]\nversion=26.08\n[UiSettings]\nColorScheme=RingoDark\nColorSchemePath=RingoDark.colors\n",
        )?;
        write_file_mkdir(
            &self.flatpak_cfg.join("kdenlive-flatpakrc"),
            b"[version]\nversion=26.08\n[UiSettings]\nColorScheme=SolarizedDark\nColorSchemePath=SolarizedDark.colors\n",
        )?;
        Ok(())
    }

    fn apply_with(
        &self,
        mode: &str,
        native: &str,
        owner: &str,
        assets_override: Option<&str>,
    ) -> Result<Output, String> {
        let mut cmd = Command::new(&self.binary);
        cmd.arg(mode)
            .env("PATH", &self.fakebin)
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", &self.xdg_config)
            .env("XDG_DATA_HOME", &self.xdg_data)
            .env("XDG_STATE_HOME", &self.xdg_state)
            .env("XDG_RUNTIME_DIR", &self.xdg_runtime)
            .env("FAKE_MOCK_MODE", "accent")
            .env("FAKE_LOG", &self.log)
            .env("FAKE_ACCENT", native)
            .env("FAKE_OWNER", owner)
            .env("FAKE_ICON_FILE", &self.icon_file)
            .env(
                "RINGO_APPEARANCE_ACCENT_ASSETS",
                assets_override.unwrap_or(&self.asset_root.to_string_lossy()),
            );
        cmd.output()
            .map_err(|e| format!("spawn {}: {e}", self.binary.display()))
    }

    fn apply(&self, mode: &str, native: &str) -> Result<Output, String> {
        let out = self.apply_with(mode, native, "true", None)?;
        vassert!(
            out.status.success(),
            "apply {mode}/{native} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(out)
    }

    fn read_log(&self) -> Vec<Vec<String>> {
        let Ok(txt) = fs::read_to_string(&self.log) else {
            return Vec::new();
        };
        txt.lines()
            .filter(|l| !l.trim().is_empty())
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }
}

pub fn run() -> i32 {
    let asset_root = match std::env::var("RINGO_ACCENT_ASSETS") {
        Ok(v) if !v.is_empty() && Path::new(&v).is_dir() => PathBuf::from(v),
        _ => {
            eprintln!("RINGO_ACCENT_ASSETS must be explicit nonempty existing directory");
            return 1;
        }
    };
    let binary = match find_binary("RINGO_APPEARANCE_APPLY", "ringo-appearance-apply") {
        Some(p) => p,
        None => {
            eprintln!("ringo-appearance-apply is required");
            return 1;
        }
    };

    let mut suite = Suite::new("accent_runtime");

    suite.run("test_all9x2", || -> TestResult {
        let bx = RtBox::new(&binary, &asset_root)?;
        for &(native, nrgb) in NATIVE_ACCENTS {
            for &mode in MODES {
                let r = bx.apply(mode, native)?;
                let stderr = String::from_utf8_lossy(&r.stderr);
                vassert_eq!(stderr, "", "{native}/{mode} stderr");
                let expected_gtk = gtk_name(native, mode);
                for root in [&bx.xdg_config, &bx.flatpak_cfg] {
                    for ver in ["gtk-3.0", "gtk-4.0"] {
                        let ini = root.join(ver).join("settings.ini");
                        vassert!(ini.is_file(), "{} missing", ini.display());
                        let raw = fs::read(&ini).map_err(|e| e.to_string())?;
                        vassert!(raw.windows(2).any(|w| w == b"\r\n"), "CRLF lost");
                        let text = String::from_utf8_lossy(&raw);
                        vassert!(text.contains("; comment"), "comment lost");
                        vassert!(text.contains("gtk-font-name=CustomFont 13"), "font lost");
                        vassert!(text.contains(&format!("gtk-theme-name={expected_gtk}")));
                    }
                }
                let fcitx_name = accent_variant_name(native, mode);
                let fc_text = fs::read_to_string(bx.xdg_config.join("fcitx5/conf/classicui.conf"))
                    .map_err(|e| e.to_string())?;
                vassert!(fc_text.contains(&fcitx_name));
                vassert!(fc_text.contains("UseAccentColor=False"));
                vassert!(fc_text.contains("Font=CustomFont 13"));
                vassert!(fc_text.contains("Vertical Candidate List=True"));
                vassert!(fc_text.contains("; comment"));

                let kv_text = fs::read_to_string(bx.xdg_config.join("Kvantum/kvantum.kvconfig"))
                    .map_err(|e| e.to_string())?;
                vassert!(kv_text.contains(&accent_variant_name(native, mode)));
                vassert!(kv_text.contains("unrelatedkey=val"));

                for qtc in ["qt5ct", "qt6ct"] {
                    let qtext = fs::read_to_string(bx.xdg_config.join(qtc).join(format!("{qtc}.conf")))
                        .map_err(|e| e.to_string())?;
                    let cp_q = RawIni::parse(&qtext);
                    let sel = cp_q.get("Appearance", "icon_theme").unwrap_or("");
                    if mode == "light" {
                        vassert!(sel.starts_with("Ringo-Light-"), "{qtc}: {sel}");
                    } else {
                        vassert!(sel.starts_with("RingoFoldersDark"), "{qtc}: {sel}");
                    }
                    let idx_p = bx.xdg_data.join("icons").join(sel).join("index.theme");
                    vassert!(idx_p.is_file(), "missing {}", idx_p.display());
                    let cp_idx = RawIni::from_file(&idx_p)?;
                    if mode == "light" {
                        vassert_eq!(
                            cp_idx.get("Icon Theme", "Inherits"),
                            Some("Ringo-Icons-Base-Light,WhiteSur")
                        );
                    } else {
                        vassert_eq!(cp_idx.get("Icon Theme", "Inherits"), Some("CustomDarkIcons"));
                        vassert_eq!(
                            cp_idx.get("Icon Theme", "X-NixOS-Folder-Base"),
                            Some("CustomDarkIcons")
                        );
                    }
                    vassert!(qtext.contains("general=keepfont"));
                    vassert!(qtext.contains("saved=keepgeometry"));
                    vassert!(qtext.contains("style=kvantum"));
                }

                let kde_text = fs::read_to_string(bx.xdg_config.join("kdeglobals"))
                    .map_err(|e| e.to_string())?;
                vassert!(kde_text.contains(&accent_variant_name(native, mode)));
                if mode == "dark" {
                    vassert!(kde_text.contains("BackgroundNormal=17,23,31"));
                    let cp_kde = RawIni::parse(&kde_text);
                    let kde_icon = cp_kde.get("Icons", "Theme").unwrap_or("");
                    let kde_idx = bx.xdg_data.join("icons").join(kde_icon).join("index.theme");
                    vassert!(kde_idx.is_file(), "missing {}", kde_idx.display());
                    let cp_kidx = RawIni::from_file(&kde_idx)?;
                    vassert_eq!(cp_kidx.get("Icon Theme", "Inherits"), Some("CustomDarkIcons"));
                }

                let host_fcitx_dir = bx.xdg_data.join("fcitx5/themes").join(&fcitx_name);
                vassert!(host_fcitx_dir.is_dir());
                let png_path = host_fcitx_dir.join("highlight.png");
                vassert!(png_path.is_file());
                let img = image::open(&png_path).map_err(|e| e.to_string())?.into_rgba8();
                let fill = if mode == "light" { light_rgb(nrgb) } else { nrgb };
                let px = img.get_pixel(img.width() / 2, img.height() / 2);
                vassert!(px[0].abs_diff(fill.0) <= 2, "{native}/{mode} r");
                vassert!(px[1].abs_diff(fill.1) <= 2, "{native}/{mode} g");
                vassert!(px[2].abs_diff(fill.2) <= 2, "{native}/{mode} b");
                let tc_text = fs::read_to_string(host_fcitx_dir.join("theme.conf"))
                    .map_err(|e| e.to_string())?;
                let fg_hex = rgb_to_hex(if mode == "light" { FG_LIGHT } else { FG_DARK });
                vassert!(tc_text.contains(&fg_hex));

                let state_file = bx.xdg_state.join("ringo-appearance-apply/accent.json");
                vassert!(state_file.is_file());
                let sj: serde_json::Value = serde_json::from_str(
                    &fs::read_to_string(&state_file).map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())?;
                let obj = sj.as_object().ok_or("state not object")?;
                vassert_eq!(obj.len(), 4);
                vassert_eq!(obj["version"].as_u64(), Some(1));
                vassert_eq!(obj["native"].as_str(), Some(native));
                let de = manifest_entry(&asset_root, native, "dark")?;
                let le = manifest_entry(&asset_root, native, "light")?;
                vassert_eq!(obj["color"], de["background"]);
                vassert_eq!(obj["light"], le["background"]);
            }
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("test_repeat_noop", || -> TestResult {
        let bx = RtBox::new(&binary, &asset_root)?;
        let r1 = bx.apply("light", "purple")?;
        vassert_eq!(String::from_utf8_lossy(&r1.stderr), "");
        let snap1 = snapshot_light(&bx.home);
        let r2 = bx.apply("light", "purple")?;
        vassert_eq!(String::from_utf8_lossy(&r2.stdout), "");
        vassert_eq!(String::from_utf8_lossy(&r2.stderr), "");
        vassert_eq!(snapshot_light(&bx.home), snap1);

        let r3 = bx.apply("dark", "yellow")?;
        vassert_eq!(String::from_utf8_lossy(&r3.stderr), "");
        let snap3 = snapshot_light(&bx.home);
        let r4 = bx.apply("dark", "yellow")?;
        vassert_eq!(String::from_utf8_lossy(&r4.stdout), "");
        vassert_eq!(String::from_utf8_lossy(&r4.stderr), "");
        vassert_eq!(snapshot_light(&bx.home), snap3);

        let r5 = bx.apply("light", "slate")?;
        vassert_eq!(String::from_utf8_lossy(&r5.stderr), "");
        let kde_text = fs::read_to_string(bx.xdg_config.join("kdeglobals")).map_err(|e| e.to_string())?;
        vassert!(kde_text.contains(&accent_variant_name("slate", "light")));
        vassert!(!kde_text.contains("BackgroundNormal=17,23,31"));
        let cp = RawIni::parse(&kde_text);
        let kde_dir = std::env::var("RINGO_APPEARANCE_KDE_COLORS")
            .map_err(|_| "RINGO_APPEARANCE_KDE_COLORS unset".to_string())?;
        let src = RawIni::from_file(&Path::new(&kde_dir).join("RingoLight.colors"))?;
        vassert_eq!(
            cp.get("Colors:Window", "BackgroundNormal"),
            src.get("Colors:Window", "BackgroundNormal")
        );
        for root in [&bx.xdg_config, &bx.flatpak_cfg] {
            for qtc in ["qt5ct", "qt6ct"] {
                let qt = fs::read_to_string(root.join(qtc).join(format!("{qtc}.conf")))
                    .map_err(|e| e.to_string())?;
                vassert!(qt.contains("icon_theme=Ringo-Light-slate"));
            }
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("test_malformed_manifests", || -> TestResult {
        let bx = RtBox::new(&binary, &asset_root)?;
        let r0 = bx.apply("light", "purple")?;
        vassert_eq!(String::from_utf8_lossy(&r0.stderr), "");
        let state_file = bx.xdg_state.join("ringo-appearance-apply/accent.json");
        let old_state = fs::read(&state_file).map_err(|e| e.to_string())?;
        let snap_before = snapshot_light(&bx.home);
        let bad = [
            "\"not_object\"",
            "null",
            "{\"version\":true,\"accents\":{}}",
            "{\"version\":1,\"accents\":{\"purple\":{\"light\":{\"background\":\"ZZZZZZ\"}}}}",
            "{\"version\":1,\"accents\":{\"purple\":{\"light\":{\"gtk-theme\":\"Bad\"}}}}",
            "{\"version\":1,\"accents\":{\"purple\":{\"light\":{\"gtk-source\":\"../escape\"}}}}",
        ];
        for bm in bad {
            let td = ScopedTempDir::new("bad-manifest-")?;
            fs::write(td.path().join("manifest.json"), bm).map_err(|e| e.to_string())?;
            let r = bx.apply_with("light", "purple", "true", Some(&td.path().to_string_lossy()))?;
            vassert!(!r.stderr.is_empty(), "expected stderr for {bm}");
            vassert_eq!(fs::read(&state_file).map_err(|e| e.to_string())?, old_state);
            vassert_eq!(snapshot_light(&bx.home), snap_before);
        }
        let r_empty = bx.apply_with("light", "purple", "true", Some(""))?;
        vassert!(!r_empty.stderr.is_empty());
        vassert_eq!(fs::read(&state_file).map_err(|e| e.to_string())?, old_state);
        Ok(TestOutcome::Pass)
    });

    suite.run("test_partial_unavailable", || -> TestResult {
        let bx = RtBox::new(&binary, &asset_root)?;
        let r0 = bx.apply("light", "blue")?;
        vassert_eq!(String::from_utf8_lossy(&r0.stderr), "");
        let state_file = bx.xdg_state.join("ringo-appearance-apply/accent.json");
        let old_state = fs::read(&state_file).map_err(|e| e.to_string())?;
        let sentinel = bx.xdg_data.join("themes").join(gtk_name("purple", "light"));
        if sentinel.exists() {
            fs::remove_dir_all(&sentinel).map_err(|e| e.to_string())?;
        }
        write_file_mkdir(&sentinel.join("SENTINEL"), b"do not overwrite")?;
        let gtk_settings = bx.xdg_config.join("gtk-3.0/settings.ini");
        let gtk_before = fs::read(&gtk_settings).unwrap_or_default();
        let r = bx.apply_with("light", "purple", "true", None)?;
        vassert!(!r.stderr.is_empty());
        vassert_eq!(
            fs::read_to_string(sentinel.join("SENTINEL")).map_err(|e| e.to_string())?,
            "do not overwrite"
        );
        vassert_eq!(fs::read(&state_file).map_err(|e| e.to_string())?, old_state);
        vassert_eq!(fs::read(&gtk_settings).unwrap_or_default(), gtk_before);
        let fc_text = fs::read_to_string(bx.xdg_config.join("fcitx5/conf/classicui.conf"))
            .map_err(|e| e.to_string())?;
        vassert!(fc_text.contains(&accent_variant_name("purple", "light")));
        Ok(TestOutcome::Pass)
    });

    suite.run("test_cli_subprocess", || -> TestResult {
        let bx = RtBox::new(&binary, &asset_root)?;
        let r = bx.apply("light", "purple")?;
        vassert_eq!(r.status.code(), Some(0));
        let lines = bx.read_log();
        let purple_icon = manifest_entry(&asset_root, "purple", "light")?["icon-theme"]
            .as_str()
            .unwrap_or("")
            .to_string();
        let expected_set = vec![
            "set".to_string(),
            "org.gnome.desktop.interface".to_string(),
            "icon-theme".to_string(),
            purple_icon,
        ];
        let sets: Vec<&Vec<String>> = lines
            .iter()
            .filter(|l| l.first().map(String::as_str) == Some("set"))
            .collect();
        vassert!(!sets.is_empty(), "expected icon-theme set");
        for sl in sets {
            vassert_eq!(*sl, expected_set);
        }
        let gtk_ini = RawIni::from_file(&bx.xdg_config.join("gtk-3.0/settings.ini"))?;
        vassert_eq!(
            gtk_ini.get("Settings", "gtk-theme-name"),
            Some(gtk_name("purple", "light").as_str())
        );
        vassert!(lines.iter().any(|l| l.join(" ").contains("copyq.service")));
        vassert!(lines.iter().any(|l| l.join(" ").contains("ReloadAddonConfig")));

        let _ = fs::remove_file(&bx.log);
        bx.apply("light", "purple")?;
        let lines2 = bx.read_log();
        vassert!(!lines2.iter().any(|l| {
            let j = l.join(" ");
            j.contains("restart") || j.contains("Reload")
        }));
        vassert!(!lines2.iter().any(|l| l.first().map(String::as_str) == Some("set")));

        let _ = fs::remove_file(&bx.log);
        bx.apply("light", "yellow")?;
        let lines3 = bx.read_log();
        vassert!(lines3.iter().any(|l| {
            let j = l.join(" ");
            j.contains("restart") || j.contains("Reload")
        }));

        let _ = fs::remove_file(&bx.log);
        let r4 = bx.apply_with("light", "green", "false", None)?;
        vassert!(r4.status.success());
        let lines4 = bx.read_log();
        vassert!(lines4.iter().any(|l| l.join(" ").contains("NameHasOwner")));
        vassert!(!lines4.iter().any(|l| l.join(" ").contains("ReloadAddonConfig")));
        Ok(TestOutcome::Pass)
    });

    suite.run("test_prewarm_all18", || -> TestResult {
        let bx = RtBox::new(&binary, &asset_root)?;
        let r = bx.apply("light", "purple")?;
        vassert_eq!(String::from_utf8_lossy(&r.stderr), "");
        for &(native, _) in NATIVE_ACCENTS {
            for &mode in MODES {
                let gname = gtk_name(native, mode);
                vassert!(bx.xdg_data.join("themes").join(&gname).join("gtk-3.0/gtk.css").is_file());
                vassert!(bx.xdg_data.join("themes").join(&gname).join("gtk-4.0/gtk.css").is_file());
                let icon_sel = manifest_entry(&asset_root, native, mode)?["icon-theme"]
                    .as_str()
                    .unwrap_or("")
                    .to_string();
                vassert!(bx.xdg_data.join("icons").join(icon_sel).join("index.theme").is_file());
            }
        }
        let snap = snapshot_light(&bx.home);
        let r2 = bx.apply("light", "purple")?;
        vassert_eq!(String::from_utf8_lossy(&r2.stdout), "");
        vassert_eq!(snapshot_light(&bx.home), snap);
        Ok(TestOutcome::Pass)
    });

    suite.run("test_kdenlive_fcitx_assets", || -> TestResult {
        let bx = RtBox::new(&binary, &asset_root)?;
        for &(native, _) in NATIVE_ACCENTS {
            for &mode in MODES {
                let r = bx.apply(mode, native)?;
                vassert_eq!(String::from_utf8_lossy(&r.stderr), "");
                let kname = accent_variant_name(native, mode);
                let kden_rc = fs::read_to_string(bx.xdg_config.join("kdenliverc"))
                    .map_err(|e| e.to_string())?;
                vassert!(kden_rc.contains(&kname) && kden_rc.contains(".colors"));
                let flat_rc = fs::read_to_string(bx.flatpak_cfg.join("kdenlive-flatpakrc"))
                    .map_err(|e| e.to_string())?;
                vassert!(flat_rc.contains("SolarizedDark") && !flat_rc.contains(&kname));
                let fc_text = fs::read_to_string(bx.xdg_config.join("fcitx5/conf/classicui.conf"))
                    .map_err(|e| e.to_string())?;
                vassert!(fc_text.contains(&format!("Theme={}", accent_variant_name(native, mode))));
                vassert!(fc_text.contains(&format!("DarkTheme={}", accent_variant_name(native, "dark"))));
                vassert!(fc_text.contains("UseAccentColor=False"));
                vassert!(fc_text.contains("Font=CustomFont 13"));
                vassert!(fc_text.contains("; comment"));
                let flatpak_data = bx.flatpak_cfg.parent().unwrap().join("data");
                for root in [&bx.xdg_data, &flatpak_data] {
                    for &m2 in MODES {
                        let tdir = root.join("fcitx5/themes").join(accent_variant_name(native, m2));
                        vassert!(tdir.join("highlight.png").is_file());
                        vassert!(tdir.join("panel.png").is_file());
                    }
                }
            }
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("test_multicolor_matugen_pipeline", || -> TestResult {
        let Some(matugen_bin) = which("matugen") else {
            vskip!("matugen binary not found in PATH");
        };
        let matugen_dir = matugen_bin.parent().unwrap().to_path_buf();
        let bx = RtBox::new(&binary, &asset_root)?;

        let wp_red = bx.home.join("wall-red.png");
        RgbImage::from_pixel(128, 128, Rgb([210, 42, 48]))
            .save_with_format(&wp_red, ImageFormat::Png)
            .map_err(|e| e.to_string())?;
        let wp_svg = bx.home.join("wall-green.svg");
        fs::write(
            &wp_svg,
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"128\" height=\"128\"><rect width=\"128\" height=\"128\" fill=\"#2e9e4f\"/></svg>",
        )
        .map_err(|e| e.to_string())?;

        for root in [&bx.xdg_config, &bx.flatpak_cfg] {
            write_file_mkdir(&root.join("gtk-4.0/matugen-colors.css"), b"/* placeholder */\n")?;
        }

        let state_file = bx.home.join("gsettings.json");
        let init_gs = serde_json::json!({
            "org.gnome.desktop.interface accent-color": "blue",
            "org.gnome.desktop.interface gtk-theme": "Ringo-Dark",
            "org.gnome.desktop.interface icon-theme": "Ringo-Icons-Dark",
            "org.gnome.desktop.interface color-scheme": "prefer-dark",
            "org.gnome.desktop.background picture-options": "zoom",
            "org.gnome.desktop.background picture-uri": file_uri(&wp_red),
            "org.gnome.desktop.background picture-uri-dark": file_uri(&wp_red),
            "org.gnome.desktop.background primary-color": "#3584e4",
            "org.ringo.shell.extensions.desktop accent-color-choice": "multicolor",
            "org.ringo.shell.extensions.desktop multicolor-native-accent": "",
        });
        fs::write(&state_file, serde_json::to_string(&init_gs).unwrap()).map_err(|e| e.to_string())?;

        let path_env = format!("{}:{}", bx.fakebin.display(), matugen_dir.display());
        let run_mg = |mode: &str| -> Result<(), String> {
            let out = Command::new(&bx.binary)
                .arg(mode)
                .env("PATH", &path_env)
                .env("HOME", &bx.home)
                .env("XDG_CONFIG_HOME", &bx.xdg_config)
                .env("XDG_DATA_HOME", &bx.xdg_data)
                .env("XDG_STATE_HOME", &bx.xdg_state)
                .env("XDG_RUNTIME_DIR", &bx.xdg_runtime)
                .env("FAKE_MOCK_MODE", "matugen_gs")
                .env("FAKE_GS_FILE", &state_file)
                .env("RINGO_DESKTOP_SCHEMA_DIR", "/fake/schemas")
                .env("RINGO_APPEARANCE_ACCENT_ASSETS", &bx.asset_root)
                .output()
                .map_err(|e| format!("spawn binary: {e}"))?;
            vassert!(
                out.status.success(),
                "matugen {mode} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            Ok(())
        };
        let read_gs = || -> Result<serde_json::Value, String> {
            let s = fs::read_to_string(&state_file).map_err(|e| e.to_string())?;
            serde_json::from_str(&s).map_err(|e| e.to_string())
        };

        // 1. PNG wallpaper extraction
        run_mg("dark")?;
        let gs = read_gs()?;
        vassert!(
            gs["org.gnome.desktop.interface gtk-theme"]
                .as_str()
                .unwrap_or("")
                .starts_with("Ringo-Dark-matugen-")
        );
        vassert_eq!(
            gs["org.gnome.desktop.interface gtk-theme"],
            gs["org.gnome.desktop.interface icon-theme"]
        );
        vassert_eq!(
            gs["org.ringo.shell.extensions.desktop multicolor-native-accent"],
            gs["org.gnome.desktop.interface accent-color"]
        );

        let pal_json = bx.xdg_state.join("ringo-appearance-apply/matugen-palette.json");
        vassert!(pal_json.is_file());
        let pal_data: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&pal_json).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        vassert_eq!(pal_data["active"].as_bool(), Some(true));
        let h = pal_data["hash"].as_str().unwrap_or("").to_string();
        vassert_eq!(h.len(), 8);

        let accent_json: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(bx.xdg_state.join("ringo-appearance-apply/accent.json"))
                .map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        vassert_eq!(accent_json["mode"].as_str(), Some("multicolor"));
        vassert_eq!(accent_json["color"], pal_data["dark"]["primary"]);
        vassert_eq!(accent_json["light"], pal_data["light"]["primary"]);

        let dp = pal_data["dark"]["primary"].as_str().unwrap_or("");
        let lp = pal_data["light"]["primary"].as_str().unwrap_or("");
        for root in [&bx.xdg_config, &bx.flatpak_cfg] {
            let css = fs::read_to_string(root.join("gtk-4.0/matugen-colors.css")).map_err(|e| e.to_string())?;
            vassert!(css.contains(dp) && css.contains(lp));
            vassert!(
                fs::read_to_string(root.join("Kvantum/kvantum.kvconfig"))
                    .map_err(|e| e.to_string())?
                    .contains(&format!("RingoAccentDark-matugen-{h}"))
            );
            vassert!(
                fs::read_to_string(root.join("qt6ct/qt6ct.conf"))
                    .map_err(|e| e.to_string())?
                    .contains(&format!("RingoAccentDark-matugen-{h}.conf"))
            );
            vassert!(
                fs::read_to_string(root.join("fcitx5/conf/classicui.conf"))
                    .map_err(|e| e.to_string())?
                    .contains(&format!("Theme=RingoAccentDark-matugen-{h}"))
            );
            vassert!(
                fs::read_to_string(root.join("kdeglobals"))
                    .map_err(|e| e.to_string())?
                    .contains(&format!("ColorScheme=RingoAccentDark-matugen-{h}"))
            );
        }
        vassert!(bx.xdg_config.join("matugen/colors.css").is_file());
        vassert!(
            fs::read_to_string(bx.xdg_config.join("kdenliverc"))
                .map_err(|e| e.to_string())?
                .contains(&format!("RingoAccentDark-matugen-{h}"))
        );
        vassert!(
            fs::read_to_string(bx.flatpak_cfg.join("kdenlive-flatpakrc"))
                .map_err(|e| e.to_string())?
                .contains("SolarizedDark")
        );
        let fp_data = bx.flatpak_cfg.parent().unwrap().join("data");
        vassert!(!fp_data.join("themes").join(format!("Ringo-Dark-matugen-{h}")).exists());
        vassert!(!fp_data.join("icons").join(format!("Ringo-Dark-matugen-{h}")).exists());

        // 2. Repeat uses cache
        let snap1: BTreeMap<String, (usize, (i64, i64))> = snapshot_light(&bx.home)
            .into_iter()
            .map(|(k, (b, t))| (k, (b.len(), t)))
            .collect();
        run_mg("dark")?;
        let snap2: BTreeMap<String, (usize, (i64, i64))> = snapshot_light(&bx.home)
            .into_iter()
            .map(|(k, (b, t))| (k, (b.len(), t)))
            .collect();
        vassert_eq!(snap1, snap2);

        // 3. Switch to SVG wallpaper
        let mut gs = read_gs()?;
        gs["org.gnome.desktop.background picture-uri"] = serde_json::json!(file_uri(&wp_svg));
        gs["org.gnome.desktop.background picture-uri-dark"] = serde_json::json!(file_uri(&wp_svg));
        fs::write(&state_file, serde_json::to_string(&gs).unwrap()).map_err(|e| e.to_string())?;
        run_mg("light")?;
        let pal3: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&pal_json).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        vassert!(pal3["hash"].as_str().unwrap_or("") != h);
        // Previously generated matugen themes remain cached for instant switch-back.
        vassert!(bx.xdg_data.join("themes").join(format!("Ringo-Dark-matugen-{h}")).exists());

        // 4. External fixed accent override
        let mut gs = read_gs()?;
        let cur_accent = gs["org.gnome.desktop.interface accent-color"].as_str().unwrap_or("");
        let ext_native = if cur_accent != "purple" { "purple" } else { "teal" };
        gs["org.gnome.desktop.interface accent-color"] = serde_json::json!(ext_native);
        fs::write(&state_file, serde_json::to_string(&gs).unwrap()).map_err(|e| e.to_string())?;
        run_mg("dark")?;
        let gs_after = read_gs()?;
        vassert_eq!(
            gs_after["org.ringo.shell.extensions.desktop accent-color-choice"].as_str(),
            Some(ext_native)
        );
        vassert_eq!(
            gs_after["org.ringo.shell.extensions.desktop multicolor-native-accent"].as_str(),
            Some("")
        );
        vassert!(!pal_json.exists());
        vassert!(
            !fs::read_to_string(bx.xdg_config.join("gtk-4.0/matugen-colors.css"))
                .map_err(|e| e.to_string())?
                .contains("--accent-bg-color")
        );
        vassert!(
            !fs::read_to_string(bx.flatpak_cfg.join("gtk-4.0/matugen-colors.css"))
                .map_err(|e| e.to_string())?
                .contains("--accent-bg-color")
        );
        let ext_aj: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(bx.xdg_state.join("ringo-appearance-apply/accent.json"))
                .map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        vassert_eq!(ext_aj["native"].as_str(), Some(ext_native));
        vassert!(ext_aj.get("mode").is_none());

        // 5. Solid color fallback
        let mut gs = gs_after;
        gs["org.ringo.shell.extensions.desktop accent-color-choice"] = serde_json::json!("multicolor");
        gs["org.gnome.desktop.background picture-options"] = serde_json::json!("none");
        gs["org.gnome.desktop.background primary-color"] = serde_json::json!("#8e44ad");
        fs::write(&state_file, serde_json::to_string(&gs).unwrap()).map_err(|e| e.to_string())?;
        run_mg("dark")?;
        let pal4: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&pal_json).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        vassert_eq!(pal4["source_color"].as_str(), Some("#8e44ad"));

        // 6. Switch back to fixed blue
        let mut gs = read_gs()?;
        gs["org.ringo.shell.extensions.desktop accent-color-choice"] = serde_json::json!("blue");
        gs["org.gnome.desktop.interface accent-color"] = serde_json::json!("blue");
        fs::write(&state_file, serde_json::to_string(&gs).unwrap()).map_err(|e| e.to_string())?;
        run_mg("dark")?;
        vassert!(!pal_json.exists());
        vassert!(
            !fs::read_to_string(bx.xdg_config.join("gtk-4.0/matugen-colors.css"))
                .map_err(|e| e.to_string())?
                .contains("--accent-bg-color")
        );
        let dark_theme = pal4["dark_theme"].as_str().unwrap_or("");
        vassert!(bx.xdg_data.join("themes").join(dark_theme).exists());

        // 7. Manual accent palette mode (applies user hex codes without spawning matugen)
        let manual_payload = serde_json::json!({
            "theme": "tokyonight",
            "light": {
                "primary": "#2e7de9",
                "on_primary": "#ffffff",
                "secondary": "#9854f1",
                "tertiary": "#007197",
                "surface": "#e1e2e7",
                "surface_container": "#d0d5e3",
                "on_surface": "#3760bf",
                "on_surface_variant": "#6172b0",
                "outline": "#a8aecb",
                "error": "#c64343"
            },
            "dark": {
                "primary": "#7aa2f7",
                "on_primary": "#1a1b26",
                "secondary": "#bb9af7",
                "tertiary": "#7dcfff",
                "surface": "#1a1b26",
                "surface_container": "#24283b",
                "on_surface": "#c0caf5",
                "on_surface_variant": "#565f89",
                "outline": "#414868",
                "error": "#f7768e"
            }
        });
        let mut gs = read_gs()?;
        gs["org.ringo.shell.extensions.desktop accent-color-choice"] = serde_json::json!("manual");
        gs["org.ringo.shell.extensions.desktop multicolor-native-accent"] = serde_json::json!("");
        gs["org.ringo.shell.extensions.desktop manual-accent-palette"] =
            serde_json::json!(serde_json::to_string(&manual_payload).unwrap());
        fs::write(&state_file, serde_json::to_string(&gs).unwrap()).map_err(|e| e.to_string())?;
        run_mg("dark")?;
        let manual_pal: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&pal_json).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        vassert_eq!(manual_pal["active"].as_bool(), Some(true));
        vassert_eq!(manual_pal["source_color"].as_str(), Some("#7aa2f7"));
        let manual_aj: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(bx.xdg_state.join("ringo-appearance-apply/accent.json"))
                .map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        vassert_eq!(manual_aj["mode"].as_str(), Some("manual"));
        vassert_eq!(manual_aj["color"].as_str(), Some("#7aa2f7"));
        vassert_eq!(manual_aj["light"].as_str(), Some("#2e7de9"));
        let manual_css = fs::read_to_string(bx.xdg_config.join("gtk-4.0/matugen-colors.css"))
            .map_err(|e| e.to_string())?;
        vassert!(manual_css.contains("--accent-bg-color: #7aa2f7;"));
        vassert!(manual_css.contains("--accent-bg-color: #2e7de9;"));
        vassert!(manual_css.contains("--window-bg-color: #1a1b26;"));

        // 8. Switch back from manual to fixed blue and confirm active markers clear while caches persist
        let mut gs = read_gs()?;
        gs["org.ringo.shell.extensions.desktop accent-color-choice"] = serde_json::json!("blue");
        gs["org.gnome.desktop.interface accent-color"] = serde_json::json!("blue");
        fs::write(&state_file, serde_json::to_string(&gs).unwrap()).map_err(|e| e.to_string())?;
        run_mg("dark")?;
        vassert!(!pal_json.exists());
        vassert!(
            !fs::read_to_string(bx.xdg_config.join("gtk-4.0/matugen-colors.css"))
                .map_err(|e| e.to_string())?
                .contains("--accent-bg-color")
        );
        vassert!(bx.xdg_data.join("themes").join(dark_theme).exists());

        // 9. Explicit cache clear deletes retained matugen themes and matugen-cache.json
        let cleared = crate::clear_appearance_caches_in(
            &[
                (bx.xdg_config.clone(), bx.xdg_data.clone(), true),
                (bx.flatpak_cfg.clone(), fp_data.clone(), false),
            ],
            &bx.xdg_state,
        );
        vassert!(cleared.removed_dirs >= 1);
        vassert!(cleared.freed_bytes > 0);
        vassert!(!bx.xdg_data.join("themes").join(format!("Ringo-Dark-matugen-{h}")).exists());
        vassert!(!bx.xdg_data.join("themes").join(dark_theme).exists());
        vassert!(!bx.xdg_state.join("ringo-appearance-apply/matugen-cache.json").exists());
        Ok(TestOutcome::Pass)
    });

    suite.finish()
}
