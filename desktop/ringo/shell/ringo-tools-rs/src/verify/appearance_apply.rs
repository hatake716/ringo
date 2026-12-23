//! Native Rust port of `desktop/ringo/ui/tests/test_appearance_apply.py`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use crate::verify::{
    RawIni, ScopedTempDir, Suite, TestOutcome, TestResult, contents_dir, find_binary,
    link_mock_bins, percent_decode, percent_encode_all, snapshot_dir, wcag_contrast,
    write_file_mkdir,
};
use crate::{vassert, vassert_eq, vfail, vskip};

const KDE_WM_COLOR_KEYS: &[&str] = &[
    "activeBackground",
    "activeBlend",
    "activeForeground",
    "inactiveBackground",
    "inactiveBlend",
    "inactiveForeground",
];

const KDE_MANAGED_KEYS: &[(&str, &str)] = &[
    ("General", "ColorScheme"),
    ("General", "Name"),
    ("General", "ColorSchemeHash"),
    ("Icons", "Theme"),
    ("WM", "activeBackground"),
    ("WM", "activeBlend"),
    ("WM", "activeForeground"),
    ("WM", "inactiveBackground"),
    ("WM", "inactiveBlend"),
    ("WM", "inactiveForeground"),
];

const KDENLIVE_MARK: &str = "RingoAppearanceColorSchemePath";
const KDENLIVE_USER_CHOICE: &str = "chosen-in-kdenlive";
const RESTORABLE: &[&str] = &["qt5ct/qt5ct.conf", "qt6ct/qt6ct.conf", "kdeglobals"];

const GTK3_SETTINGS: &str = "\
[Settings]
# 利用者のメモ: フォントは Geist
gtk-cursor-theme-name=WhiteSur-cursors
gtk-cursor-theme-size=24
gtk-application-prefer-dark-theme=true
gtk-decoration-layout=close,minimize,maximize:
gtk-enable-animations=true
gtk-font-name=Geist 11
gtk-icon-theme-name=Ringo-Icons-Dark
gtk-theme-name=WhiteSur-Dark
";

const GTK4_SETTINGS: &str = "\
[Settings]
gtk-cursor-theme-name=WhiteSur-cursors
gtk-decoration-layout=close,minimize,maximize:
gtk-icon-theme-name=Ringo-Icons-Dark
gtk-theme-name=WhiteSur-Dark
gtk-hint-font-metrics=true
";

const KVANTUM: &str = "[General]\ntheme=RingoDark\n";

const QT5CT: &str = "\
[Appearance]
color_scheme_path=/usr/share/qt5ct/colors/airy.conf
custom_palette=true
standard_dialogs=xdgdesktopportal

[Fonts]
fixed=\"Geist Mono,11,-1,5,50,0,0,0,0,0\"

[Interface]
double_click_interval=400
";

const QT6CT: &str = "\
[Appearance]
style=kvantum
icon_theme=Ringo-Icons-Dark
standard_dialogs=xdgdesktopportal
";

const CLASSICUI: &str = "\
# Initial macOS-inspired Fcitx configuration.  Once copied into the user
# profile it remains editable and is not overwritten by later logins.
Vertical Candidate List=False
WheelForPaging=True
Font=Geist 11
MenuFont=Geist 11
TrayFont=Geist SemiBold 10
Theme=ringo-glass
DarkTheme=ringo-glass
UseDarkTheme=True
UseAccentColor=True
PerScreenDPI=False
ForceWaylandDPI=0
EnableFractionalScale=True
";

const KDEGLOBALS: &str = "\
[ColorEffects:Disabled]
Color=56,56,56
ColorEffect=3

[Colors:Button]
BackgroundNormal=184,184,184
ForegroundNormal=250,250,250

[Colors:Cosmic]
Leftover=1

[General]
ColorScheme=CosmicDark
ColorSchemeHash=a054744e5da530142f039caa182148b170643d2e
Name=COSMIC Dark
TerminalApplication=kgx
fixed=Geist Mono,11,-1,5,400,0,0,0,0,0,0,0,0,0,0,1

[Icons]
Theme=breeze-dark

[KDE]
widgetStyle=kvantum

[KFileDialog Settings]
Show hidden files=false

[WM]
activeBackground=230,230,230
activeFont=Geist,11,-1,5,600,0,0,0,0,0
activeForeground=0,0,0
";

const KDENLIVE_RC: &str = "\
[Recent Profiles]
recentProfileNames=HD 1080p 29.97 fps,HD 1080p 23.98 fps
recentProfiles=atsc_1080p_2997,atsc_1080p_2398

[UiSettings]
ColorScheme=BreezeDark
ColorSchemePath=BreezeDark.colors

[bin]
treeviewheaders=AAAA/wAAAAAAAAABAAAAAAAAAAABAAAAAAAAAAAAAAAJ/gEAAAAIAAAABgAAACcAAAADAAAARQ==

[startup]
lastSeenVersionMajor=26

[version]
version=26.08.1
";

fn colors_file(scheme: &str, bg: &str) -> String {
    format!(
        "[ColorEffects:Disabled]\nColor={bg}\nContrastAmount=0.65\n\n\
         [ColorEffects:Inactive]\nEnable=false\n\n\
         [Colors:Button]\nBackgroundNormal={bg}\nForegroundNormal=1,2,3\n\n\
         [Colors:Header]\nBackgroundNormal={bg}\n\n\
         [Colors:Header][Inactive]\nBackgroundNormal={bg}\n\n\
         [Colors:View]\nBackgroundNormal={bg}\n\n\
         [General]\nColorScheme={scheme}\nName={scheme} Title\nshadeSortColumn=true\n\n\
         [KDE]\ncontrast=4\n\n\
         [WM]\nactiveBackground={bg}\ninactiveBackground={bg}\nframe=not-a-colour\n"
    )
}

fn is_strict() -> bool {
    std::env::var("RINGO_APPEARANCE_STRICT").is_ok_and(|v| v == "1")
}

fn themes_dir() -> PathBuf {
    std::env::var("RINGO_APPEARANCE_THEMES")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("desktop/ringo/themes"))
}

fn appearance_js() -> PathBuf {
    std::env::var("RINGO_APPEARANCE_JS")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("desktop/ringo/extensions/ringo-desktop/lib/appearance.js"))
}

fn appearance_doc() -> PathBuf {
    std::env::var("RINGO_APPEARANCE_DOC")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("desktop/ringo/docs/APPEARANCE.md"))
}

fn nix_source_path(env: &str, default_name: &str) -> PathBuf {
    std::env::var(env)
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("desktop/ringo/ui").join(default_name))
}

struct Sandbox {
    binary: PathBuf,
    _td: ScopedTempDir,
    root: PathBuf,
    home: PathBuf,
    config: PathBuf,
    apps: PathBuf,
    state: PathBuf,
    runtime: PathBuf,
    bin: PathBuf,
    colors: PathBuf,
    log: PathBuf,
}

impl Sandbox {
    fn new(binary: &Path) -> Result<Self, String> {
        let td = ScopedTempDir::new("appearance-apply-")?;
        let root = td.path().to_path_buf();
        let home = root.join("home");
        let config = home.join(".config");
        let apps = home.join(".var/app");
        let state = root.join("state");
        let runtime = root.join("runtime");
        let bin = root.join("bin");
        let colors = root.join("color-schemes");
        let log = root.join("calls.jsonl");
        for d in [&home, &runtime, &bin, &colors] {
            fs::create_dir_all(d).map_err(|e| format!("mkdir {}: {e}", d.display()))?;
        }
        link_mock_bins(&bin)?;
        fs::write(colors.join("RingoLight.colors"), colors_file("RingoLight", "255,255,255"))
            .map_err(|e| e.to_string())?;
        fs::write(colors.join("RingoDark.colors"), colors_file("RingoDark", "36,36,36"))
            .map_err(|e| e.to_string())?;
        Ok(Self {
            binary: binary.to_path_buf(),
            _td: td,
            root,
            home,
            config,
            apps,
            state,
            runtime,
            bin,
            colors,
            log,
        })
    }

    fn write(&self, rel: &str, text: &str, base: Option<&Path>) -> Result<PathBuf, String> {
        let p = base.unwrap_or(&self.config).join(rel);
        write_file_mkdir(&p, text.as_bytes())?;
        Ok(p)
    }

    fn app(&self, app_id: &str) -> PathBuf {
        self.apps.join(app_id).join("config")
    }

    fn seed_themes(&self, base: Option<&Path>) -> Result<(), String> {
        let b = base.unwrap_or(&self.config);
        for theme in ["RingoLight", "RingoDark"] {
            self.write(&format!("Kvantum/{theme}/{theme}.kvconfig"), "[%General]\n", Some(b))?;
        }
        if b != self.config {
            let data = b.parent().unwrap().join("data");
            for theme in ["ringo-glass", "ringo-glass-light"] {
                self.write(&format!("fcitx5/themes/{theme}/theme.conf"), "[Metadata]\n", Some(&data))?;
            }
        }
        Ok(())
    }

    fn seed_config(&self, base: Option<&Path>) -> Result<(), String> {
        self.write("gtk-3.0/settings.ini", GTK3_SETTINGS, base)?;
        self.write("gtk-4.0/settings.ini", GTK4_SETTINGS, base)?;
        self.write("Kvantum/kvantum.kvconfig", KVANTUM, base)?;
        self.write("qt5ct/qt5ct.conf", QT5CT, base)?;
        self.write("qt6ct/qt6ct.conf", QT6CT, base)?;
        self.write("fcitx5/conf/classicui.conf", CLASSICUI, base)?;
        self.write("kdeglobals", KDEGLOBALS, base)?;
        self.seed_themes(base)
    }

    fn run_args(&self, args: &[&str], overrides: &[(&str, Option<&str>)]) -> Result<Output, String> {
        let _ = fs::remove_file(&self.log);
        let mut env: BTreeMap<String, String> = BTreeMap::from([
            ("HOME".into(), self.home.to_string_lossy().into_owned()),
            ("XDG_CONFIG_HOME".into(), self.config.to_string_lossy().into_owned()),
            ("XDG_STATE_HOME".into(), self.state.to_string_lossy().into_owned()),
            ("XDG_RUNTIME_DIR".into(), self.runtime.to_string_lossy().into_owned()),
            ("PATH".into(), self.bin.to_string_lossy().into_owned()),
            ("FAKE_MOCK_MODE".into(), "appearance".into()),
            ("FAKE_LOG".into(), self.log.to_string_lossy().into_owned()),
            ("RINGO_APPEARANCE_KDE_COLORS".into(), self.colors.to_string_lossy().into_owned()),
            ("LANG".into(), "C.UTF-8".into()),
        ]);
        for &(k, v) in overrides {
            match v {
                Some(val) => {
                    env.insert(k.to_string(), val.to_string());
                }
                None => {
                    env.remove(k);
                }
            }
        }
        let mut cmd = Command::new(&self.binary);
        cmd.args(args).env_clear().envs(env);
        cmd.output()
            .map_err(|e| format!("spawn {}: {e}", self.binary.display()))
    }

    fn run_ok(&self, args: &[&str], overrides: &[(&str, Option<&str>)]) -> Result<Output, String> {
        let out = self.run_args(args, overrides)?;
        vassert!(
            out.status.success(),
            "exit {:?}: {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(out)
    }

    fn calls(&self) -> Vec<Vec<String>> {
        let Ok(txt) = fs::read_to_string(&self.log) else {
            return Vec::new();
        };
        txt.lines()
            .filter(|l| !l.trim().is_empty())
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    fn saved(&self) -> BTreeMap<String, Vec<u8>> {
        let dir = self.state.join("ringo-appearance-apply/before-light");
        let mut out = BTreeMap::new();
        let Ok(rd) = fs::read_dir(dir) else {
            return out;
        };
        for e in rd.filter_map(|x| x.ok()) {
            let key = percent_decode(&e.file_name().to_string_lossy());
            if let Ok(bytes) = fs::read(e.path()) {
                out.insert(key, bytes);
            }
        }
        out
    }
}

fn scheme_groups(ini: &RawIni) -> Vec<(String, Vec<(String, String)>)> {
    ini.sections()
        .iter()
        .filter(|s| s.starts_with("Colors:") || s.starts_with("ColorEffects:"))
        .map(|s| {
            let items = ini
                .items(s)
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            (s.clone(), items)
        })
        .collect()
}

fn contract_names(text: &str) -> Result<BTreeMap<String, BTreeMap<String, String>>, String> {
    let mut in_sec = false;
    let mut sec_lines = Vec::new();
    for line in text.lines() {
        if line.starts_with("## 4.") {
            in_sec = true;
            continue;
        }
        if in_sec && line.starts_with("## ") {
            break;
        }
        if in_sec {
            sec_lines.push(line);
        }
    }
    vassert!(!sec_lines.is_empty(), "APPEARANCE.md に §4 が無い");
    let mut light = BTreeMap::new();
    let mut dark = BTreeMap::new();
    for line in sec_lines {
        let trimmed = line.trim().trim_matches('|');
        let cells: Vec<&str> = trimmed.split('|').map(str::trim).collect();
        if cells.len() < 2 {
            continue;
        }
        let (label, value) = (cells[0], cells[1]);
        let first_tick = |s: &str| -> Option<String> {
            let a = s.find('`')?;
            let b = s[a + 1..].find('`')?;
            Some(s[a + 1..a + 1 + b].to_string())
        };
        let pair_key = match label {
            "アイコン" => Some("icon-theme"),
            "Kvantum" => Some("kvantum"),
            "fcitx5 テーマ" => Some("fcitx"),
            "Kdenlive の配色" => Some("kdenlive-colors"),
            _ => None,
        };
        if label == "Shell + GTK テーマ (ライト)" {
            if let Some(v) = first_tick(value) {
                light.insert("gtk-theme".to_string(), v);
            }
        } else if label == "Shell + GTK テーマ (ダーク)" {
            if let Some(v) = first_tick(value) {
                dark.insert("gtk-theme".to_string(), v);
            }
        } else if let Some(pk) = pair_key {
            let rest = value
                .strip_prefix("ライト `")
                .ok_or_else(|| format!("APPEARANCE.md §4 の {label} の行が読めない: {value}"))?;
            let end_l = rest
                .find("` / ダーク `")
                .ok_or_else(|| format!("APPEARANCE.md §4 の {label} の行が読めない: {value}"))?;
            let lval = &rest[..end_l];
            let rrest = &rest[end_l + "` / ダーク `".len()..];
            let rval = rrest
                .strip_suffix('`')
                .ok_or_else(|| format!("APPEARANCE.md §4 の {label} の行が読めない: {value}"))?;
            light.insert(pk.to_string(), lval.to_string());
            dark.insert(pk.to_string(), rval.to_string());
        }
    }
    Ok(BTreeMap::from([
        ("light".to_string(), light),
        ("dark".to_string(), dark),
    ]))
}

fn js_const_names(text: &str, constant: &str) -> Result<BTreeMap<String, String>, String> {
    let needle = format!("const {constant} = Object.freeze({{");
    let start = text
        .find(&needle)
        .ok_or_else(|| format!("appearance.js に {constant} が無い"))?;
    let body_start = start + needle.len();
    let end = text[body_start..]
        .find("});")
        .ok_or_else(|| format!("appearance.js の {constant} が閉じていない"))?;
    let body = &text[body_start..body_start + end];
    let mut map = BTreeMap::new();
    for entry in body.split(',') {
        let t = entry.trim();
        for mode in ["light", "dark"] {
            let pref = format!("{mode}:");
            if let Some(rest) = t.strip_prefix(&pref) {
                let r = rest.trim();
                if let Some(after) = r.strip_prefix('\'') {
                    if let Some(q) = after.find('\'') {
                        map.insert(mode.to_string(), after[..q].to_string());
                    }
                }
            }
        }
    }
    Ok(map)
}

fn nix_block(text: &str, name: &str, where_name: &str) -> Result<String, String> {
    let prefix = format!("  {name} = ");
    let mut search = text;
    let mut offset = 0;
    while let Some(pos) = search.find(&prefix) {
        let abs = offset + pos;
        let at_line_start = abs == 0 || text.as_bytes()[abs - 1] == b'\n';
        if at_line_start {
            let after = &text[abs..];
            if let Some(open) = after.find("''\n") {
                let body_start = open + 3;
                if let Some(close) = after[body_start..].find("\n  '';") {
                    return Ok(after[body_start..body_start + close].to_string());
                }
            }
        }
        offset = abs + prefix.len();
        search = &text[offset..];
    }
    Err(format!("{where_name} に {name} が無い"))
}

fn shell_for_words(text: &str, var: &str) -> Option<Vec<String>> {
    let needle = format!("for {var} in ");
    for line in text.lines() {
        let t = line.trim_start();
        if let Some(rest) = t.strip_prefix(&needle) {
            if let Some(end) = rest.find("; do") {
                return Some(rest[..end].split_whitespace().map(str::to_string).collect());
            }
        }
    }
    None
}

fn parse_rgb_triple(val: Option<&str>) -> Result<(u8, u8, u8), String> {
    let s = val.unwrap_or("");
    let parts: Vec<&str> = s.split(',').collect();
    if parts.len() != 3 {
        return Err(format!("R,G,B の色ではない: {s:?}"));
    }
    let r = parts[0].trim().parse::<u8>().map_err(|_| format!("R,G,B の色ではない: {s:?}"))?;
    let g = parts[1].trim().parse::<u8>().map_err(|_| format!("R,G,B の色ではない: {s:?}"))?;
    let b = parts[2].trim().parse::<u8>().map_err(|_| format!("R,G,B の色ではない: {s:?}"))?;
    Ok((r, g, b))
}

fn is_hex_6_or_8(s: &str) -> bool {
    let Some(h) = s.strip_prefix('#') else {
        return false;
    };
    (h.len() == 6 || h.len() == 8) && h.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn require_or_skip<T>(val: Option<T>, reason: &str) -> Result<Result<T, String>, String> {
    match val {
        Some(v) => Ok(Ok(v)),
        None if is_strict() => Err(format!("{reason} (RINGO_APPEARANCE_STRICT=1)")),
        None => Ok(Err(reason.to_string())),
    }
}

pub fn run() -> i32 {
    let mut suite = Suite::new("appearance_apply");
    let binary_opt = find_binary("RINGO_APPEARANCE_APPLY", "ringo-appearance-apply");

    let mk_box = || -> Result<Result<Sandbox, String>, String> {
        let Some(ref bin) = binary_opt else {
            return require_or_skip(None, "ringo-appearance-apply が PATH に無い");
        };
        Ok(Ok(Sandbox::new(bin)?))
    };

    macro_rules! sandbox {
        () => {
            match mk_box()? {
                Ok(b) => b,
                Err(r) => vskip!("{r}"),
            }
        };
    }

    // --- ApplyTests ---
    suite.run("ApplyTests::test_light_rewrites_host_files_key_by_key", || -> TestResult {
        let bx = sandbox!();
        bx.seed_config(None)?;
        let out = bx.run_ok(&["light"], &[])?;
        vassert_eq!(String::from_utf8_lossy(&out.stderr), "");
        let cfg = &bx.config;
        let expected_gtk3 = GTK3_SETTINGS
            .replace("gtk-application-prefer-dark-theme=true\n", "")
            .replace("gtk-icon-theme-name=Ringo-Icons-Dark", "gtk-icon-theme-name=Ringo-Icons-Light")
            .replace("gtk-theme-name=WhiteSur-Dark", "gtk-theme-name=Ringo-Light");
        vassert_eq!(fs::read_to_string(cfg.join("gtk-3.0/settings.ini")).map_err(|e| e.to_string())?, expected_gtk3);
        let expected_gtk4 = format!(
            "{}gtk-interface-color-scheme=light\n",
            GTK4_SETTINGS
                .replace("gtk-icon-theme-name=Ringo-Icons-Dark", "gtk-icon-theme-name=Ringo-Icons-Light")
                .replace("gtk-theme-name=WhiteSur-Dark", "gtk-theme-name=Ringo-Light")
        );
        vassert_eq!(fs::read_to_string(cfg.join("gtk-4.0/settings.ini")).map_err(|e| e.to_string())?, expected_gtk4);
        vassert_eq!(fs::read_to_string(cfg.join("Kvantum/kvantum.kvconfig")).map_err(|e| e.to_string())?, "[General]\ntheme=RingoLight\n");
        vassert_eq!(
            fs::read_to_string(cfg.join("qt5ct/qt5ct.conf")).map_err(|e| e.to_string())?,
            QT5CT.replace("standard_dialogs=xdgdesktopportal\n", "standard_dialogs=xdgdesktopportal\nicon_theme=Ringo-Icons-Light\n")
        );
        vassert_eq!(
            fs::read_to_string(cfg.join("qt6ct/qt6ct.conf")).map_err(|e| e.to_string())?,
            QT6CT.replace("icon_theme=Ringo-Icons-Dark", "icon_theme=Ringo-Icons-Light")
        );
        vassert_eq!(
            fs::read_to_string(cfg.join("fcitx5/conf/classicui.conf")).map_err(|e| e.to_string())?,
            CLASSICUI.replace("Theme=ringo-glass\nDark", "Theme=ringo-glass-light\nDark")
        );
        let kde = RawIni::from_file_with_toplevel(&cfg.join("kdeglobals"))?;
        vassert_eq!(
            kde.sections(),
            &[
                "TopLevel",
                "ColorEffects:Disabled",
                "ColorEffects:Inactive",
                "Colors:Button",
                "Colors:Header",
                "Colors:Header][Inactive",
                "Colors:View",
                "General",
                "Icons",
                "KDE",
                "KFileDialog Settings",
                "WM",
            ]
        );
        vassert_eq!(kde.get("Colors:Button", "BackgroundNormal"), Some("255,255,255"));
        vassert_eq!(kde.get("Colors:Cosmic", "Leftover"), None);
        vassert_eq!(kde.get("ColorEffects:Disabled", "ColorEffect"), None);
        vassert_eq!(kde.get("General", "ColorScheme"), Some("RingoLight"));
        vassert_eq!(kde.get("General", "Name"), Some("RingoLight Title"));
        vassert_eq!(kde.get("General", "ColorSchemeHash"), None);
        vassert_eq!(kde.get("General", "TerminalApplication"), Some("kgx"));
        vassert_eq!(kde.get("General", "shadeSortColumn"), None);
        vassert_eq!(kde.get("Icons", "Theme"), Some("Ringo-Icons-Light"));
        vassert_eq!(kde.get("WM", "activeBackground"), Some("255,255,255"));
        vassert_eq!(kde.get("WM", "inactiveBackground"), Some("255,255,255"));
        vassert_eq!(kde.get("WM", "activeFont"), Some("Geist,11,-1,5,600,0,0,0,0,0"));
        vassert_eq!(kde.get("WM", "frame"), None);
        vassert_eq!(kde.get("KDE", "widgetStyle"), Some("kvantum"));
        vassert_eq!(kde.get("KDE", "contrast"), None);
        vassert_eq!(kde.get("KFileDialog Settings", "Show hidden files"), Some("false"));

        let saved = bx.saved();
        vassert_eq!(saved.len(), 3);
        vassert_eq!(saved.get(&cfg.join("qt5ct/qt5ct.conf").to_string_lossy().into_owned()), Some(&QT5CT.as_bytes().to_vec()));
        vassert_eq!(saved.get(&cfg.join("qt6ct/qt6ct.conf").to_string_lossy().into_owned()), Some(&QT6CT.as_bytes().to_vec()));
        vassert_eq!(saved.get(&cfg.join("kdeglobals").to_string_lossy().into_owned()), Some(&KDEGLOBALS.as_bytes().to_vec()));
        let calls = bx.calls();
        vassert!(calls.contains(&vec!["systemctl", "--user", "--no-block", "try-restart", "copyq.service"].into_iter().map(String::from).collect()));
        vassert!(calls.contains(&vec!["gdbus", "call", "--session", "--dest", "org.fcitx.Fcitx5", "--object-path", "/controller", "--method", "org.fcitx.Fcitx.Controller1.ReloadAddonConfig", "classicui"].into_iter().map(String::from).collect()));
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_dark_keeps_todays_look", || -> TestResult {
        let bx = sandbox!();
        bx.seed_config(None)?;
        bx.run_ok(&["dark"], &[])?;
        let cfg = &bx.config;
        vassert_eq!(
            fs::read_to_string(cfg.join("gtk-3.0/settings.ini")).map_err(|e| e.to_string())?,
            GTK3_SETTINGS
                .replace("gtk-application-prefer-dark-theme=true\n", "")
                .replace("gtk-theme-name=WhiteSur-Dark", "gtk-theme-name=Ringo-Dark")
        );
        vassert_eq!(
            fs::read_to_string(cfg.join("gtk-4.0/settings.ini")).map_err(|e| e.to_string())?,
            format!("{}gtk-interface-color-scheme=dark\n", GTK4_SETTINGS.replace("gtk-theme-name=WhiteSur-Dark", "gtk-theme-name=Ringo-Dark"))
        );
        vassert_eq!(fs::read_to_string(cfg.join("Kvantum/kvantum.kvconfig")).map_err(|e| e.to_string())?, KVANTUM);
        vassert_eq!(fs::read_to_string(cfg.join("qt5ct/qt5ct.conf")).map_err(|e| e.to_string())?, QT5CT);
        vassert_eq!(fs::read_to_string(cfg.join("qt6ct/qt6ct.conf")).map_err(|e| e.to_string())?, QT6CT);
        vassert_eq!(fs::read_to_string(cfg.join("fcitx5/conf/classicui.conf")).map_err(|e| e.to_string())?, CLASSICUI);
        vassert_eq!(fs::read_to_string(cfg.join("kdeglobals")).map_err(|e| e.to_string())?, KDEGLOBALS);
        vassert!(!bx.state.exists());
        vassert!(bx.calls().is_empty());
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_light_then_dark_restores_exactly", || -> TestResult {
        let bx = sandbox!();
        bx.seed_config(None)?;
        let fp = bx.app("org.example.Qt");
        bx.seed_config(Some(&fp))?;
        let seeded = contents_dir(&bx.home);
        bx.run_ok(&["light"], &[])?;
        vassert_eq!(bx.saved().len(), 6);
        let out = bx.run_ok(&["dark"], &[])?;
        vassert_eq!(String::from_utf8_lossy(&out.stderr), "");
        let after = contents_dir(&bx.home);
        for base in [".config", ".var/app/org.example.Qt/config"] {
            for rel in RESTORABLE.iter().chain(&["Kvantum/kvantum.kvconfig", "fcitx5/conf/classicui.conf"]) {
                let k = format!("{base}/{rel}");
                vassert_eq!(after.get(&k), seeded.get(&k), "{rel}");
            }
        }
        vassert!(bx.saved().is_empty());
        vassert!(bx.calls().contains(&vec!["systemctl", "--user", "--no-block", "try-restart", "copyq.service"].into_iter().map(String::from).collect()));
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_second_run_writes_nothing", || -> TestResult {
        let bx = sandbox!();
        bx.seed_config(None)?;
        let fp = bx.app("org.example.App");
        bx.seed_config(Some(&fp))?;
        for mode in ["light", "dark"] {
            bx.run_ok(&[mode], &[])?;
            let before = snapshot_dir(&bx.home);
            let saved = bx.saved();
            let out = bx.run_ok(&[mode], &[])?;
            vassert_eq!(String::from_utf8_lossy(&out.stdout), "");
            vassert_eq!(String::from_utf8_lossy(&out.stderr), "");
            vassert_eq!(snapshot_dir(&bx.home), before);
            vassert_eq!(bx.saved(), saved);
            vassert!(bx.calls().is_empty());
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_switching_back_equals_switching_once", || -> TestResult {
        let bx = sandbox!();
        bx.seed_config(None)?;
        bx.run_ok(&["dark"], &[])?;
        let direct = contents_dir(&bx.home);
        let other = sandbox!();
        other.seed_config(None)?;
        for mode in ["light", "dark", "light", "dark"] {
            other.run_ok(&[mode], &[])?;
        }
        vassert_eq!(contents_dir(&other.home), direct);
        vassert!(other.saved().is_empty());
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_edits_made_in_light_survive_the_restore", || -> TestResult {
        let bx = sandbox!();
        bx.seed_config(None)?;
        bx.run_ok(&["light"], &[])?;
        let kdeglobals = bx.config.join("kdeglobals");
        let edited_kde = format!(
            "{}\n[PreviewSettings]\nMaximumRemoteSize=0\n",
            fs::read_to_string(&kdeglobals).map_err(|e| e.to_string())?.replace("Show hidden files=false", "Show hidden files=true")
        );
        fs::write(&kdeglobals, edited_kde).map_err(|e| e.to_string())?;
        let qt5ct = bx.config.join("qt5ct/qt5ct.conf");
        let edited_qt5 = fs::read_to_string(&qt5ct).map_err(|e| e.to_string())?.replace("double_click_interval=400", "double_click_interval=500");
        fs::write(&qt5ct, edited_qt5).map_err(|e| e.to_string())?;
        bx.run_ok(&["dark"], &[])?;
        let kde = RawIni::from_file_with_toplevel(&kdeglobals)?;
        let orig = RawIni::parse_with_toplevel(KDEGLOBALS);
        vassert_eq!(scheme_groups(&kde), scheme_groups(&orig));
        for &(sec, key) in KDE_MANAGED_KEYS {
            vassert_eq!(kde.get(sec, key), orig.get(sec, key), "{sec}/{key}");
        }
        vassert_eq!(kde.get("WM", "activeFont"), Some("Geist,11,-1,5,600,0,0,0,0,0"));
        vassert_eq!(kde.get("WM", "inactiveBackground"), None);
        vassert_eq!(kde.get("KFileDialog Settings", "Show hidden files"), Some("true"));
        vassert_eq!(kde.get("PreviewSettings", "MaximumRemoteSize"), Some("0"));
        vassert_eq!(
            fs::read_to_string(&qt5ct).map_err(|e| e.to_string())?,
            QT5CT.replace("double_click_interval=400", "double_click_interval=500")
        );
        vassert!(bx.saved().is_empty());
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_light_again_keeps_the_first_copy", || -> TestResult {
        let bx = sandbox!();
        bx.seed_config(None)?;
        bx.run_ok(&["light"], &[])?;
        let kdeglobals = bx.config.join("kdeglobals");
        let t = fs::read_to_string(&kdeglobals).map_err(|e| e.to_string())?.replace("ColorScheme=RingoLight", "ColorScheme=Breeze");
        fs::write(&kdeglobals, t).map_err(|e| e.to_string())?;
        bx.run_ok(&["light"], &[])?;
        vassert_eq!(RawIni::from_file_with_toplevel(&kdeglobals)?.get("General", "ColorScheme"), Some("RingoLight"));
        vassert_eq!(bx.saved().get(&kdeglobals.to_string_lossy().into_owned()), Some(&KDEGLOBALS.as_bytes().to_vec()));
        bx.run_ok(&["dark"], &[])?;
        vassert_eq!(fs::read_to_string(&kdeglobals).map_err(|e| e.to_string())?, KDEGLOBALS);
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_dark_changes_a_file_changed_in_dark_after_the_copy", || -> TestResult {
        let bx = sandbox!();
        bx.seed_config(None)?;
        for mode in ["light", "dark"] {
            bx.run_ok(&[mode], &[])?;
        }
        let kdeglobals = bx.config.join("kdeglobals");
        let edited = KDEGLOBALS.replace("Theme=breeze-dark", "Theme=Papirus-Dark");
        fs::write(&kdeglobals, &edited).map_err(|e| e.to_string())?;
        for mode in ["light", "dark"] {
            bx.run_ok(&[mode], &[])?;
        }
        vassert_eq!(fs::read_to_string(&kdeglobals).map_err(|e| e.to_string())?, edited);
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_dark_without_copy_replaces_light_names", || -> TestResult {
        let bx = sandbox!();
        let kdeglobals = bx.write("kdeglobals", KDEGLOBALS, None)?;
        let qt6ct = bx.write("qt6ct/qt6ct.conf", QT6CT, None)?;
        bx.run_ok(&["light"], &[])?;
        fs::remove_dir_all(&bx.state).map_err(|e| e.to_string())?;
        let out = bx.run_ok(&["dark"], &[])?;
        vassert_eq!(String::from_utf8_lossy(&out.stderr), "");
        let kde = RawIni::from_file_with_toplevel(&kdeglobals)?;
        vassert_eq!(kde.get("General", "ColorScheme"), Some("RingoDark"));
        vassert_eq!(kde.get("General", "Name"), Some("RingoDark Title"));
        vassert_eq!(kde.get("Colors:Button", "BackgroundNormal"), Some("36,36,36"));
        vassert_eq!(kde.get("WM", "activeBackground"), Some("36,36,36"));
        vassert_eq!(kde.get("Icons", "Theme"), Some("Ringo-Icons-Dark"));
        vassert_eq!(RawIni::from_file_with_toplevel(&qt6ct)?.get("Appearance", "icon_theme"), Some("Ringo-Icons-Dark"));
        vassert!(!bx.state.exists());
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_dark_without_copy_and_without_dark_colors", || -> TestResult {
        let bx = sandbox!();
        let kdeglobals = bx.write("kdeglobals", KDEGLOBALS, None)?;
        bx.run_ok(&["light"], &[])?;
        fs::remove_dir_all(&bx.state).map_err(|e| e.to_string())?;
        fs::remove_file(bx.colors.join("RingoDark.colors")).map_err(|e| e.to_string())?;
        let light = fs::read_to_string(&kdeglobals).map_err(|e| e.to_string())?;
        let out = bx.run_ok(&["dark"], &[])?;
        vassert!(String::from_utf8_lossy(&out.stderr).contains("RingoDark.colors"));
        vassert_eq!(fs::read_to_string(&kdeglobals).map_err(|e| e.to_string())?, light);
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_dark_restores_without_the_light_colors", || -> TestResult {
        let bx = sandbox!();
        let kdeglobals = bx.write("kdeglobals", KDEGLOBALS, None)?;
        bx.run_ok(&["light"], &[])?;
        let out = bx.run_ok(&["dark"], &[("RINGO_APPEARANCE_KDE_COLORS", None)])?;
        vassert_eq!(String::from_utf8_lossy(&out.stderr), "");
        let kde = RawIni::from_file_with_toplevel(&kdeglobals)?;
        let orig = RawIni::parse_with_toplevel(KDEGLOBALS);
        vassert_eq!(scheme_groups(&kde), scheme_groups(&orig));
        for &(sec, key) in KDE_MANAGED_KEYS {
            vassert_eq!(kde.get(sec, key), orig.get(sec, key), "{sec}/{key}");
        }
        vassert!(bx.saved().is_empty());
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_copy_that_cannot_be_saved_blocks_the_edit", || -> TestResult {
        let bx = sandbox!();
        bx.seed_config(None)?;
        let blocker = bx.root.join("not-a-directory");
        fs::write(&blocker, "").map_err(|e| e.to_string())?;
        let bstr = blocker.to_string_lossy().into_owned();
        let out = bx.run_ok(&["light"], &[("XDG_STATE_HOME", Some(&bstr))])?;
        vassert!(String::from_utf8_lossy(&out.stderr).contains("写し"));
        for (rel, text) in [("kdeglobals", KDEGLOBALS), ("qt5ct/qt5ct.conf", QT5CT), ("qt6ct/qt6ct.conf", QT6CT)] {
            vassert_eq!(fs::read_to_string(bx.config.join(rel)).map_err(|e| e.to_string())?, text, "{rel}");
        }
        vassert_eq!(
            RawIni::from_file_with_toplevel(&bx.config.join("Kvantum/kvantum.kvconfig"))?.get("General", "theme"),
            Some("RingoLight")
        );
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_copy_is_dropped_with_the_file", || -> TestResult {
        let bx = sandbox!();
        let kdeglobals = bx.write("kdeglobals", KDEGLOBALS, None)?;
        bx.run_ok(&["light"], &[])?;
        vassert_eq!(bx.saved().len(), 1);
        fs::remove_file(&kdeglobals).map_err(|e| e.to_string())?;
        bx.run_ok(&["dark"], &[])?;
        vassert!(!kdeglobals.exists());
        vassert!(bx.saved().is_empty());
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_default_state_home", || -> TestResult {
        let bx = sandbox!();
        let qt6ct = bx.write("qt6ct/qt6ct.conf", QT6CT, None)?;
        bx.run_ok(&["light"], &[("XDG_STATE_HOME", None)])?;
        let slot = bx
            .home
            .join(".local/state/ringo-appearance-apply/before-light")
            .join(percent_encode_all(&qt6ct.to_string_lossy()));
        vassert_eq!(fs::read_to_string(&slot).map_err(|e| e.to_string())?, QT6CT);
        vassert_eq!(fs::metadata(&slot).map_err(|e| e.to_string())?.mode() & 0o777, 0o600);
        bx.run_ok(&["dark"], &[("XDG_STATE_HOME", None)])?;
        vassert!(!slot.exists());
        vassert_eq!(fs::read_to_string(&qt6ct).map_err(|e| e.to_string())?, QT6CT);
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_flatpak_private_configs", || -> TestResult {
        let bx = sandbox!();
        let full = bx.app("org.example.Full");
        bx.seed_config(Some(&full))?;
        fs::create_dir_all(bx.app("org.example.Empty")).map_err(|e| e.to_string())?;
        fs::create_dir_all(bx.apps.join("org.example.NoConfig/data")).map_err(|e| e.to_string())?;
        fs::write(bx.apps.join("stray-file"), "not an app\n").map_err(|e| e.to_string())?;
        let before_keys: BTreeSet<String> = snapshot_dir(&bx.home).into_keys().collect();
        bx.run_ok(&["light"], &[])?;
        let after_keys: BTreeSet<String> = snapshot_dir(&bx.home).into_keys().collect();
        vassert_eq!(after_keys, before_keys);
        vassert_eq!(RawIni::from_file_with_toplevel(&full.join("gtk-3.0/settings.ini"))?.get("Settings", "gtk-theme-name"), Some("Ringo-Light"));
        vassert_eq!(
            fs::read_to_string(full.join("gtk-4.0/settings.ini")).map_err(|e| e.to_string())?,
            GTK4_SETTINGS
                .replace("gtk-icon-theme-name=Ringo-Icons-Dark", "gtk-icon-theme-name=Ringo-Icons-Light")
                .replace("gtk-theme-name=WhiteSur-Dark", "gtk-theme-name=Ringo-Light")
        );
        vassert_eq!(RawIni::from_file_with_toplevel(&full.join("Kvantum/kvantum.kvconfig"))?.get("General", "theme"), Some("RingoLight"));
        vassert_eq!(RawIni::from_file_with_toplevel(&full.join("qt6ct/qt6ct.conf"))?.get("Appearance", "icon_theme"), Some("Ringo-Icons-Light"));
        vassert_eq!(RawIni::from_file_with_toplevel(&full.join("fcitx5/conf/classicui.conf"))?.get("TopLevel", "Theme"), Some("ringo-glass-light"));
        vassert_eq!(RawIni::from_file_with_toplevel(&full.join("kdeglobals"))?.get("General", "ColorScheme"), Some("RingoLight"));
        vassert!(!bx.calls().iter().any(|c| c.first().map(String::as_str) == Some("gdbus")));
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_light_theme_not_yet_delivered", || -> TestResult {
        let bx = sandbox!();
        bx.write("Kvantum/kvantum.kvconfig", KVANTUM, None)?;
        bx.write("fcitx5/conf/classicui.conf", CLASSICUI, None)?;
        let fp = bx.app("org.example.Old");
        bx.write("Kvantum/kvantum.kvconfig", KVANTUM, Some(&fp))?;
        bx.write("Kvantum/RingoDark/RingoDark.kvconfig", "", Some(&fp))?;
        bx.write("fcitx5/conf/classicui.conf", CLASSICUI, Some(&fp))?;
        bx.write("fcitx5/themes/ringo-glass/theme.conf", "", Some(&fp.parent().unwrap().join("data")))?;
        let out = bx.run_ok(&["light"], &[])?;
        vassert_eq!(fs::read_to_string(bx.config.join("Kvantum/kvantum.kvconfig")).map_err(|e| e.to_string())?, KVANTUM);
        vassert_eq!(fs::read_to_string(fp.join("Kvantum/kvantum.kvconfig")).map_err(|e| e.to_string())?, KVANTUM);
        vassert_eq!(fs::read_to_string(fp.join("fcitx5/conf/classicui.conf")).map_err(|e| e.to_string())?, CLASSICUI);
        vassert_eq!(RawIni::from_file_with_toplevel(&bx.config.join("fcitx5/conf/classicui.conf"))?.get("TopLevel", "Theme"), Some("ringo-glass-light"));
        let stderr = String::from_utf8_lossy(&out.stderr);
        let lines: Vec<&str> = stderr.lines().collect();
        vassert_eq!(lines.len(), 2, "{stderr}");
        vassert!(lines[0].contains("Kvantum のテーマ RingoLight") && lines[0].contains("2 箇所"));
        vassert!(lines[1].contains("fcitx5 のテーマ ringo-glass-light") && lines[1].contains("1 箇所"));
        bx.seed_themes(None)?;
        bx.seed_themes(Some(&fp))?;
        let out2 = bx.run_ok(&["light"], &[])?;
        vassert_eq!(String::from_utf8_lossy(&out2.stderr), "");
        vassert_eq!(RawIni::from_file_with_toplevel(&fp.join("Kvantum/kvantum.kvconfig"))?.get("General", "theme"), Some("RingoLight"));
        vassert_eq!(RawIni::from_file_with_toplevel(&fp.join("fcitx5/conf/classicui.conf"))?.get("TopLevel", "Theme"), Some("ringo-glass-light"));
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_dark_names_do_not_wait_for_themes", || -> TestResult {
        let bx = sandbox!();
        let kv = bx.write("Kvantum/kvantum.kvconfig", "[General]\ntheme=RingoLight\n", None)?;
        let fp = bx.app("org.example.Old");
        let cu = bx.write("fcitx5/conf/classicui.conf", "Theme=ringo-glass-light\n", Some(&fp))?;
        let out = bx.run_ok(&["dark"], &[])?;
        vassert_eq!(String::from_utf8_lossy(&out.stderr), "");
        vassert_eq!(RawIni::from_file_with_toplevel(&kv)?.get("General", "theme"), Some("RingoDark"));
        vassert_eq!(RawIni::from_file_with_toplevel(&cu)?.get("TopLevel", "Theme"), Some("ringo-glass"));
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_missing_files_create_nothing", || -> TestResult {
        let bx = sandbox!();
        let before = snapshot_dir(&bx.home);
        let out = bx.run_ok(&["light"], &[])?;
        vassert_eq!(format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)), "");
        vassert_eq!(snapshot_dir(&bx.home), before);
        vassert!(!bx.state.exists());
        vassert!(bx.calls().is_empty());
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_existing_settings_ini_without_section_gets_one", || -> TestResult {
        let bx = sandbox!();
        let p = bx.write("gtk-3.0/settings.ini", "# empty on purpose\n", None)?;
        bx.run_ok(&["light"], &[])?;
        vassert_eq!(
            fs::read_to_string(&p).map_err(|e| e.to_string())?,
            "# empty on purpose\n\n[Settings]\ngtk-theme-name=Ringo-Light\ngtk-icon-theme-name=Ringo-Icons-Light\n"
        );
        vassert!(!bx.config.join("gtk-4.0").exists());
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_interface_color_scheme_only_in_host_gtk4", || -> TestResult {
        let bx = sandbox!();
        let gtk3 = bx.write("gtk-3.0/settings.ini", GTK3_SETTINGS, None)?;
        let gtk4 = bx.write("gtk-4.0/settings.ini", "[Settings]\ngtk-interface-color-scheme=default\n", None)?;
        let fp = bx.app("org.example.Gtk4");
        let app_gtk4 = bx.write("gtk-4.0/settings.ini", GTK4_SETTINGS, Some(&fp))?;
        for mode in ["light", "dark", "light"] {
            bx.run_ok(&[mode], &[])?;
            vassert_eq!(RawIni::from_file_with_toplevel(&gtk4)?.get("Settings", "gtk-interface-color-scheme"), Some(mode));
            vassert_eq!(fs::read_to_string(&gtk4).map_err(|e| e.to_string())?.matches("gtk-interface-color-scheme=").count(), 1);
            vassert_eq!(RawIni::from_file_with_toplevel(&gtk3)?.get("Settings", "gtk-interface-color-scheme"), None);
            vassert_eq!(RawIni::from_file_with_toplevel(&app_gtk4)?.get("Settings", "gtk-interface-color-scheme"), None);
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_prefer_dark_is_removed_in_both_modes", || -> TestResult {
        let old_gtk4 = format!("{GTK4_SETTINGS}gtk-application-prefer-dark-theme=true\n");
        for mode in ["dark", "light"] {
            let bx = sandbox!();
            let g3 = bx.write("gtk-3.0/settings.ini", GTK3_SETTINGS, None)?;
            let g4 = bx.write("gtk-4.0/settings.ini", &old_gtk4, None)?;
            bx.run_ok(&[mode], &[])?;
            for p in [g3, g4] {
                vassert_eq!(RawIni::from_file_with_toplevel(&p)?.get("Settings", "gtk-application-prefer-dark-theme"), None);
            }
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_flatpak_mount_placeholder_is_skipped_quietly", || -> TestResult {
        let bx = sandbox!();
        let fp = bx.app("org.example.Kde");
        let ph = bx.write("kdeglobals", "", Some(&fp))?;
        fs::set_permissions(&ph, fs::Permissions::from_mode(0o444)).map_err(|e| e.to_string())?;
        bx.write("kdeglobals", KDEGLOBALS, None)?;
        for mode in ["light", "dark"] {
            let out = bx.run_ok(&[mode], &[])?;
            vassert_eq!(String::from_utf8_lossy(&out.stderr), "");
            vassert_eq!(fs::read_to_string(&ph).map_err(|e| e.to_string())?, "");
        }
        vassert_eq!(fs::read_to_string(bx.config.join("kdeglobals")).map_err(|e| e.to_string())?, KDEGLOBALS);
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_classicui_gains_dark_theme_keys", || -> TestResult {
        let bx = sandbox!();
        let p = bx.write("fcitx5/conf/classicui.conf", "Font=\"Sans 10\"\nTheme=default\n", None)?;
        bx.run_ok(&["light"], &[])?;
        vassert_eq!(
            fs::read_to_string(&p).map_err(|e| e.to_string())?,
            "Font=\"Sans 10\"\nTheme=ringo-glass-light\nDarkTheme=ringo-glass\nUseDarkTheme=True\n"
        );
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_kvantum_theme_before_any_section", || -> TestResult {
        let bx = sandbox!();
        let p = bx.write("Kvantum/kvantum.kvconfig", "theme=RingoDark\n", None)?;
        bx.seed_themes(None)?;
        bx.run_ok(&["light"], &[])?;
        vassert_eq!(fs::read_to_string(&p).map_err(|e| e.to_string())?, "theme=RingoLight\n");
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_no_argument_follows_color_scheme", || -> TestResult {
        let bx = sandbox!();
        bx.seed_config(None)?;
        let cu = bx.config.join("fcitx5/conf/classicui.conf");
        for (scheme, theme) in [
            ("prefer-light", "ringo-glass-light"),
            ("prefer-dark", "ringo-glass"),
            ("default", "ringo-glass-light"),
        ] {
            bx.run_ok(&[], &[("FAKE_COLOR_SCHEME", Some(scheme))])?;
            vassert_eq!(RawIni::from_file_with_toplevel(&cu)?.get("TopLevel", "Theme"), Some(theme));
            vassert_eq!(
                bx.calls()[0],
                vec!["gsettings", "get", "org.gnome.desktop.interface", "color-scheme"]
            );
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_unreadable_color_scheme_changes_nothing", || -> TestResult {
        let bx = sandbox!();
        bx.seed_config(None)?;
        let before = snapshot_dir(&bx.home);
        let out = bx.run_ok(&[], &[("FAKE_GSETTINGS_FAIL", Some("1"))])?;
        vassert!(String::from_utf8_lossy(&out.stderr).contains("color-scheme"));
        vassert_eq!(snapshot_dir(&bx.home), before);
        let nowhere = bx.root.join("nowhere").to_string_lossy().into_owned();
        let out2 = bx.run_ok(&[], &[("PATH", Some(&nowhere))])?;
        vassert!(String::from_utf8_lossy(&out2.stderr).contains("gsettings"));
        vassert_eq!(snapshot_dir(&bx.home), before);
        vassert!(!bx.state.exists());
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_invalid_arguments", || -> TestResult {
        let bx = sandbox!();
        bx.seed_config(None)?;
        let before = snapshot_dir(&bx.home);
        for args in [vec!["sepia"], vec!["light", "dark"], vec![""]] {
            let out = bx.run_args(&args, &[])?;
            vassert_eq!(out.status.code(), Some(2));
            vassert!(String::from_utf8_lossy(&out.stderr).contains("light|dark"));
        }
        vassert_eq!(snapshot_dir(&bx.home), before);
        vassert!(bx.calls().is_empty());
        let help = bx.run_args(&["--help"], &[])?;
        vassert_eq!(help.status.code(), Some(0));
        vassert!(String::from_utf8_lossy(&help.stdout).contains("light|dark"));
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_restart_and_reload_only_for_what_changed", || -> TestResult {
        let bx = sandbox!();
        bx.write("fcitx5/conf/classicui.conf", CLASSICUI, None)?;
        bx.run_ok(&["light"], &[])?;
        let names: Vec<String> = bx.calls().into_iter().map(|c| c[0].clone()).collect();
        vassert_eq!(names, vec!["gdbus", "gdbus"]);

        let other = sandbox!();
        other.write("Kvantum/kvantum.kvconfig", KVANTUM, None)?;
        other.seed_themes(None)?;
        other.run_ok(&["light"], &[])?;
        vassert_eq!(
            other.calls(),
            vec![vec!["systemctl", "--user", "--no-block", "try-restart", "copyq.service"]]
        );

        let third = sandbox!();
        third.write("gtk-3.0/settings.ini", GTK3_SETTINGS, None)?;
        third.run_ok(&["light"], &[])?;
        vassert!(third.calls().is_empty());
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_fcitx_that_is_not_running_is_not_started", || -> TestResult {
        let bx = sandbox!();
        bx.write("fcitx5/conf/classicui.conf", CLASSICUI, None)?;
        bx.run_ok(&["light"], &[("FAKE_FCITX_OWNER", Some("false"))])?;
        let calls = bx.calls();
        vassert_eq!(calls.len(), 1);
        vassert!(calls[0].iter().any(|a| a == "org.freedesktop.DBus.NameHasOwner"));
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_kdeglobals_without_color_schemes_is_skipped", || -> TestResult {
        let bx = sandbox!();
        bx.seed_config(None)?;
        let out = bx.run_ok(&["light"], &[("RINGO_APPEARANCE_KDE_COLORS", None)])?;
        vassert!(String::from_utf8_lossy(&out.stderr).contains("RINGO_APPEARANCE_KDE_COLORS"));
        vassert_eq!(fs::read_to_string(bx.config.join("kdeglobals")).map_err(|e| e.to_string())?, KDEGLOBALS);
        vassert!(!bx.saved().contains_key(&bx.config.join("kdeglobals").to_string_lossy().into_owned()));
        vassert_eq!(
            RawIni::from_file_with_toplevel(&bx.config.join("Kvantum/kvantum.kvconfig"))?.get("General", "theme"),
            Some("RingoLight")
        );
        fs::remove_file(bx.colors.join("RingoLight.colors")).map_err(|e| e.to_string())?;
        let out2 = bx.run_ok(&["light"], &[])?;
        vassert!(String::from_utf8_lossy(&out2.stderr).contains("RingoLight.colors"));
        vassert_eq!(fs::read_to_string(bx.config.join("kdeglobals")).map_err(|e| e.to_string())?, KDEGLOBALS);
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_no_kdeglobals_no_message", || -> TestResult {
        let bx = sandbox!();
        bx.write("Kvantum/kvantum.kvconfig", KVANTUM, None)?;
        bx.seed_themes(None)?;
        let out = bx.run_ok(&["light"], &[("RINGO_APPEARANCE_KDE_COLORS", None)])?;
        vassert_eq!(String::from_utf8_lossy(&out.stderr), "");
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_broken_files_are_left_alone", || -> TestResult {
        let bx = sandbox!();
        bx.seed_config(None)?;
        fs::remove_file(bx.config.join("gtk-4.0/settings.ini")).map_err(|e| e.to_string())?;
        fs::create_dir(bx.config.join("gtk-4.0/settings.ini")).map_err(|e| e.to_string())?;
        fs::write(bx.config.join("Kvantum/kvantum.kvconfig"), b"[General]\ntheme=RingoDark\n\0\0\xff").map_err(|e| e.to_string())?;
        fs::set_permissions(bx.config.join("fcitx5/conf/classicui.conf"), fs::Permissions::from_mode(0o444)).map_err(|e| e.to_string())?;
        let dangling = bx.config.join("qt5ct/qt5ct.conf");
        fs::remove_file(&dangling).map_err(|e| e.to_string())?;
        std::os::unix::fs::symlink(bx.root.join("gone.conf"), &dangling).map_err(|e| e.to_string())?;
        let ro_kde = bx.config.join("kdeglobals");
        fs::set_permissions(&ro_kde, fs::Permissions::from_mode(0o444)).map_err(|e| e.to_string())?;
        let before = snapshot_dir(&bx.home);
        let out = bx.run_ok(&["light"], &[])?;
        let stderr = String::from_utf8_lossy(&out.stderr);
        for frag in ["gtk-4.0/settings.ini", "kvantum.kvconfig", "classicui.conf", "qt5ct.conf", "kdeglobals"] {
            vassert!(stderr.contains(frag), "missing {frag} in {stderr}");
        }
        let after = snapshot_dir(&bx.home);
        for rel in [
            ".config/Kvantum/kvantum.kvconfig",
            ".config/fcitx5/conf/classicui.conf",
            ".config/qt5ct/qt5ct.conf",
            ".config/kdeglobals",
        ] {
            vassert_eq!(after.get(rel), before.get(rel), "{rel}");
        }
        vassert!(!bx.saved().contains_key(&ro_kde.to_string_lossy().into_owned()));
        vassert_eq!(RawIni::from_file_with_toplevel(&bx.config.join("gtk-3.0/settings.ini"))?.get("Settings", "gtk-theme-name"), Some("Ringo-Light"));
        vassert_eq!(RawIni::from_file_with_toplevel(&bx.config.join("qt6ct/qt6ct.conf"))?.get("Appearance", "icon_theme"), Some("Ringo-Icons-Light"));
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_non_utf8_bytes_survive", || -> TestResult {
        let bx = sandbox!();
        let p = bx.config.join("kdeglobals");
        let mut original = KDEGLOBALS.as_bytes().to_vec();
        original.extend_from_slice(b"\n[Latin1]\nName=caf\xe9\n");
        write_file_mkdir(&p, &original)?;
        bx.run_ok(&["light"], &[])?;
        let mid = fs::read(&p).map_err(|e| e.to_string())?;
        vassert!(mid.ends_with(b"[Latin1]\nName=caf\xe9\n"));
        bx.run_ok(&["dark"], &[])?;
        vassert_eq!(fs::read(&p).map_err(|e| e.to_string())?, original);
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_symlink_is_followed_and_kept", || -> TestResult {
        let bx = sandbox!();
        let dotfiles = bx.home.join("dotfiles");
        let target = bx.write("classicui.conf", CLASSICUI, Some(&dotfiles))?;
        let link = bx.config.join("fcitx5/conf/classicui.conf");
        fs::create_dir_all(link.parent().unwrap()).map_err(|e| e.to_string())?;
        std::os::unix::fs::symlink(&target, &link).map_err(|e| e.to_string())?;
        let kde_target = bx.write("kdeglobals", KDEGLOBALS, Some(&dotfiles))?;
        let kde_link = bx.config.join("kdeglobals");
        std::os::unix::fs::symlink(&kde_target, &kde_link).map_err(|e| e.to_string())?;
        bx.run_ok(&["light"], &[])?;
        vassert!(fs::symlink_metadata(&link).map_err(|e| e.to_string())?.file_type().is_symlink());
        vassert_eq!(RawIni::from_file_with_toplevel(&target)?.get("TopLevel", "Theme"), Some("ringo-glass-light"));
        vassert!(fs::symlink_metadata(&kde_link).map_err(|e| e.to_string())?.file_type().is_symlink());
        vassert_eq!(RawIni::from_file_with_toplevel(&kde_target)?.get("General", "ColorScheme"), Some("RingoLight"));
        bx.run_ok(&["dark"], &[])?;
        vassert!(fs::symlink_metadata(&kde_link).map_err(|e| e.to_string())?.file_type().is_symlink());
        vassert_eq!(fs::read_to_string(&kde_target).map_err(|e| e.to_string())?, KDEGLOBALS);
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_mode_is_kept", || -> TestResult {
        let bx = sandbox!();
        let p = bx.write("Kvantum/kvantum.kvconfig", KVANTUM, None)?;
        fs::set_permissions(&p, fs::Permissions::from_mode(0o600)).map_err(|e| e.to_string())?;
        bx.seed_themes(None)?;
        bx.run_ok(&["light"], &[])?;
        vassert_eq!(fs::metadata(&p).map_err(|e| e.to_string())?.mode() & 0o777, 0o600);
        let files: Vec<String> = fs::read_dir(p.parent().unwrap())
            .map_err(|e| e.to_string())?
            .filter_map(|e| e.ok())
            .filter(|e| e.path().is_file())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        vassert_eq!(files, vec!["kvantum.kvconfig"]);
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_relative_xdg_config_home_is_ignored", || -> TestResult {
        let bx = sandbox!();
        bx.seed_config(None)?;
        bx.run_ok(&["light"], &[("XDG_CONFIG_HOME", Some("relative/config"))])?;
        vassert_eq!(
            RawIni::from_file_with_toplevel(&bx.config.join("Kvantum/kvantum.kvconfig"))?.get("General", "theme"),
            Some("RingoLight")
        );
        Ok(TestOutcome::Pass)
    });

    suite.run("ApplyTests::test_real_whitesur_color_schemes", || -> TestResult {
        let dir_opt = std::env::var("RINGO_APPEARANCE_KDE_COLORS")
            .ok()
            .filter(|d| Path::new(d).join("RingoLight.colors").exists());
        let dir = match require_or_skip(dir_opt, "RINGO_APPEARANCE_KDE_COLORS が無い")? {
            Ok(d) => d,
            Err(r) => vskip!("{r}"),
        };
        let bx = sandbox!();
        let kdeglobals = bx.write("kdeglobals", KDEGLOBALS, None)?;
        let check = |scheme: &str, icons: &str| -> Result<(), String> {
            let kde = RawIni::from_file_with_toplevel(&kdeglobals)?;
            let src = RawIni::from_file_with_toplevel(&Path::new(&dir).join(format!("{scheme}.colors")))?;
            vassert_eq!(kde.get("General", "ColorScheme"), Some(scheme));
            vassert_eq!(kde.get("General", "Name"), src.get("General", "Name"));
            vassert_eq!(kde.get("Icons", "Theme"), Some(icons));
            vassert_eq!(scheme_groups(&kde), scheme_groups(&src));
            for &key in KDE_WM_COLOR_KEYS {
                vassert_eq!(kde.get("WM", key), src.get("WM", key), "{key}");
            }
            Ok(())
        };
        bx.run_ok(&["light"], &[("RINGO_APPEARANCE_KDE_COLORS", Some(&dir))])?;
        check("RingoLight", "Ringo-Icons-Light")?;
        bx.run_ok(&["dark"], &[("RINGO_APPEARANCE_KDE_COLORS", Some(&dir))])?;
        vassert_eq!(fs::read_to_string(&kdeglobals).map_err(|e| e.to_string())?, KDEGLOBALS);
        bx.run_ok(&["light"], &[("RINGO_APPEARANCE_KDE_COLORS", Some(&dir))])?;
        fs::remove_dir_all(&bx.state).map_err(|e| e.to_string())?;
        bx.run_ok(&["dark"], &[("RINGO_APPEARANCE_KDE_COLORS", Some(&dir))])?;
        check("RingoDark", "Ringo-Icons-Dark")?;
        Ok(TestOutcome::Pass)
    });

    // --- KdenliveTests ---
    let seed_schemes = |bx: &Sandbox| -> Result<(), String> {
        let dir = bx.home.join(".local/share/color-schemes");
        bx.write("RingoLight.colors", "[General]\n", Some(&dir))?;
        bx.write("RingoDark.colors", "[General]\n", Some(&dir))?;
        Ok(())
    };
    let read_ui = |path: &Path| -> Result<(Option<String>, Option<String>, Option<String>), String> {
        let ini = RawIni::from_file_with_toplevel(path)?;
        Ok((
            ini.get("UiSettings", "ColorSchemePath").map(str::to_string),
            ini.get("UiSettings", "ColorScheme").map(str::to_string),
            ini.get("UiSettings", KDENLIVE_MARK).map(str::to_string),
        ))
    };

    suite.run("KdenliveTests::test_first_run_scheme_follows_appearance", || -> TestResult {
        let bx = sandbox!();
        seed_schemes(&bx)?;
        let fp = bx.app("org.kde.kdenlive");
        let path = bx.write("kdenlive-flatpakrc", KDENLIVE_RC, Some(&fp))?;
        let out = bx.run_ok(&["light"], &[])?;
        vassert_eq!(String::from_utf8_lossy(&out.stderr), "");
        vassert_eq!(read_ui(&path)?, (Some("RingoLight.colors".into()), Some("RingoLight".into()), Some("RingoLight.colors".into())));
        vassert_eq!(
            fs::read_to_string(&path).map_err(|e| e.to_string())?,
            KDENLIVE_RC.replace(
                "ColorScheme=BreezeDark\nColorSchemePath=BreezeDark.colors\n",
                &format!("ColorScheme=RingoLight\nColorSchemePath=RingoLight.colors\n{KDENLIVE_MARK}=RingoLight.colors\n")
            )
        );
        bx.run_ok(&["dark"], &[])?;
        vassert_eq!(read_ui(&path)?, (Some("RingoDark.colors".into()), Some("RingoDark".into()), Some("RingoDark.colors".into())));
        let before = snapshot_dir(&bx.home);
        bx.run_ok(&["dark"], &[])?;
        vassert_eq!(snapshot_dir(&bx.home), before);
        vassert!(!bx.calls().iter().any(|c| c[0] == "systemctl"));
        Ok(TestOutcome::Pass)
    });

    suite.run("KdenliveTests::test_system_scheme_before_the_mark_is_taken_over", || -> TestResult {
        let bx = sandbox!();
        seed_schemes(&bx)?;
        let fp = bx.app("org.kde.kdenlive");
        for (text, mark) in [
            ("[UiSettings]\nColorSchemePath=\n", None),
            ("[bin]\nx=1\n", None),
            ("[UiSettings]\nColorScheme=\n\n[version]\nversion=26.08.1\n", Some("RingoLight.colors".to_string())),
        ] {
            let path = bx.write("kdenlive-flatpakrc", text, Some(&fp))?;
            bx.run_ok(&["light"], &[])?;
            vassert_eq!(read_ui(&path)?, (Some("RingoLight.colors".into()), Some("RingoLight".into()), mark));
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("KdenliveTests::test_first_run_after_the_mark_is_not_mistaken", || -> TestResult {
        let bx = sandbox!();
        seed_schemes(&bx)?;
        let fp = bx.app("org.kde.kdenlive");
        for first_run in [Some("BreezeDark"), None] {
            let path = bx.write("kdenlive-flatpakrc", "[UiSettings]\nColorSchemePath=\n", Some(&fp))?;
            bx.run_ok(&["light"], &[])?;
            vassert_eq!(read_ui(&path)?, (Some("RingoLight.colors".into()), Some("RingoLight".into()), None));
            let mut ini = RawIni::from_file_with_toplevel(&path)?;
            match first_run {
                None => { ini.remove_option("UiSettings", "ColorScheme"); }
                Some(v) => ini.set("UiSettings", "ColorScheme", v),
            }
            fs::write(&path, format!("{}\n[version]\nversion=26.08.1\n", ini.to_string_without_toplevel())).map_err(|e| e.to_string())?;
            bx.run_ok(&["light"], &[])?;
            vassert_eq!(read_ui(&path)?, (Some("RingoLight.colors".into()), Some("RingoLight".into()), Some("RingoLight.colors".into())));
            bx.run_ok(&["dark"], &[])?;
            vassert_eq!(read_ui(&path)?, (Some("RingoDark.colors".into()), Some("RingoDark".into()), Some("RingoDark.colors".into())));
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("KdenliveTests::test_scheme_chosen_before_the_mark_is_kept", || -> TestResult {
        let bx = sandbox!();
        seed_schemes(&bx)?;
        let text = KDENLIVE_RC.replace("BreezeDark", "BreezeLight");
        let path = bx.write("kdenlive-flatpakrc", &text, Some(&bx.app("org.kde.kdenlive")))?;
        for mode in ["light", "dark"] {
            bx.run_ok(&[mode], &[])?;
            vassert_eq!(fs::read_to_string(&path).map_err(|e| e.to_string())?, text);
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("KdenliveTests::test_scheme_id_chosen_before_the_mark_is_kept", || -> TestResult {
        let bx = sandbox!();
        seed_schemes(&bx)?;
        let text = KDENLIVE_RC.replace("ColorScheme=BreezeDark\n", "ColorScheme=BreezeLight\n");
        let path = bx.write("kdenlive-flatpakrc", &text, Some(&bx.app("org.kde.kdenlive")))?;
        for mode in ["light", "dark"] {
            bx.run_ok(&[mode], &[])?;
            vassert_eq!(fs::read_to_string(&path).map_err(|e| e.to_string())?, text);
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("KdenliveTests::test_macos_scheme_chosen_before_the_mark_is_kept", || -> TestResult {
        let bx = sandbox!();
        seed_schemes(&bx)?;
        let path = bx.write(
            "kdenlive-flatpakrc",
            "[UiSettings]\nColorScheme=RingoDark\n\n[version]\nversion=26.08.1\n",
            Some(&bx.app("org.kde.kdenlive")),
        )?;
        for mode in ["light", "dark", "light"] {
            bx.run_ok(&[mode], &[])?;
            vassert_eq!(read_ui(&path)?, (None, Some("RingoDark".into()), Some(KDENLIVE_USER_CHOICE.into())));
        }
        Ok(TestOutcome::Pass)
    });

    let assert_choice_kept = |bx: &Sandbox, change: &dyn Fn(&mut RawIni)| -> Result<(), String> {
        let path = bx.write("kdenlive-flatpakrc", KDENLIVE_RC, Some(&bx.app("org.kde.kdenlive")))?;
        bx.run_ok(&["light"], &[])?;
        let mut ini = RawIni::from_file_with_toplevel(&path)?;
        change(&mut ini);
        fs::write(&path, ini.to_string_without_toplevel()).map_err(|e| e.to_string())?;
        let chosen_id = ini.get("UiSettings", "ColorScheme").map(str::to_string);
        let chosen_path = ini.get("UiSettings", "ColorSchemePath").map(str::to_string);
        for mode in ["dark", "light", "dark"] {
            bx.run_ok(&[mode], &[])?;
            let after = RawIni::from_file_with_toplevel(&path)?;
            vassert_eq!(after.get("UiSettings", "ColorScheme").map(str::to_string), chosen_id);
            vassert_eq!(after.get("UiSettings", "ColorSchemePath").map(str::to_string), chosen_path);
            vassert_eq!(after.get("UiSettings", KDENLIVE_MARK), Some(KDENLIVE_USER_CHOICE));
        }
        let before = snapshot_dir(&bx.home);
        bx.run_ok(&["light"], &[])?;
        vassert_eq!(snapshot_dir(&bx.home), before);
        Ok(())
    };

    suite.run("KdenliveTests::test_choice_made_in_kdenlive_after_the_mark_is_kept", || -> TestResult {
        let bx = sandbox!();
        seed_schemes(&bx)?;
        for choice in ["RingoDark.colors", "BreezeDark.colors", "", "BreezeLight.colors"] {
            assert_choice_kept(&bx, &|ini| ini.set("UiSettings", "ColorSchemePath", choice))?;
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("KdenliveTests::test_choice_made_in_kdenlive_2608_is_kept", || -> TestResult {
        let bx = sandbox!();
        seed_schemes(&bx)?;
        for choice in [Some("BreezeDark"), Some("RingoDark"), None] {
            assert_choice_kept(&bx, &|ini| match choice {
                None => { ini.remove_option("UiSettings", "ColorScheme"); }
                Some(v) => ini.set("UiSettings", "ColorScheme", v),
            })?;
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("KdenliveTests::test_choosing_the_old_mark_again_is_still_a_choice", || -> TestResult {
        let bx = sandbox!();
        seed_schemes(&bx)?;
        let path = bx.write("kdenlive-flatpakrc", KDENLIVE_RC, Some(&bx.app("org.kde.kdenlive")))?;
        bx.run_ok(&["light"], &[])?;
        let mut ini = RawIni::from_file_with_toplevel(&path)?;
        ini.set("UiSettings", "ColorScheme", "RingoDark");
        fs::write(&path, ini.to_string_without_toplevel()).map_err(|e| e.to_string())?;
        bx.run_ok(&["light"], &[])?;
        let mut ini2 = RawIni::from_file_with_toplevel(&path)?;
        ini2.set("UiSettings", "ColorScheme", "RingoLight");
        fs::write(&path, ini2.to_string_without_toplevel()).map_err(|e| e.to_string())?;
        for mode in ["dark", "light", "dark"] {
            bx.run_ok(&[mode], &[])?;
            vassert_eq!(RawIni::from_file_with_toplevel(&path)?.get("UiSettings", "ColorScheme"), Some("RingoLight"));
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("KdenliveTests::test_reset_by_kdenlive_is_taken_over_again", || -> TestResult {
        let bx = sandbox!();
        seed_schemes(&bx)?;
        let path = bx.write("kdenlive-flatpakrc", KDENLIVE_RC, Some(&bx.app("org.kde.kdenlive")))?;
        bx.run_ok(&["light"], &[])?;
        fs::write(&path, KDENLIVE_RC).map_err(|e| e.to_string())?;
        bx.run_ok(&["dark"], &[])?;
        vassert_eq!(read_ui(&path)?, (Some("RingoDark.colors".into()), Some("RingoDark".into()), Some("RingoDark.colors".into())));
        Ok(TestOutcome::Pass)
    });

    suite.run("KdenliveTests::test_waits_until_the_schemes_are_delivered", || -> TestResult {
        let bx = sandbox!();
        let path = bx.write("kdenlive-flatpakrc", KDENLIVE_RC, Some(&bx.app("org.kde.kdenlive")))?;
        let host = bx.write("kdenliverc", KDENLIVE_RC, None)?;
        let out = bx.run_ok(&["light"], &[])?;
        vassert_eq!(fs::read_to_string(&path).map_err(|e| e.to_string())?, KDENLIVE_RC);
        vassert_eq!(fs::read_to_string(&host).map_err(|e| e.to_string())?, KDENLIVE_RC);
        let stderr = String::from_utf8_lossy(&out.stderr);
        vassert!(stderr.contains("KDE の配色 RingoLight.colors") && stderr.contains("2 箇所"));
        seed_schemes(&bx)?;
        vassert_eq!(String::from_utf8_lossy(&bx.run_ok(&["light"], &[])?.stderr), "");
        vassert_eq!(read_ui(&path)?.0.as_deref(), Some("RingoLight.colors"));
        vassert_eq!(read_ui(&host)?.0.as_deref(), Some("RingoLight.colors"));
        Ok(TestOutcome::Pass)
    });

    suite.run("KdenliveTests::test_no_kdenlive_creates_nothing", || -> TestResult {
        let bx = sandbox!();
        seed_schemes(&bx)?;
        fs::create_dir_all(bx.app("org.kde.kdenlive")).map_err(|e| e.to_string())?;
        let before = snapshot_dir(&bx.home);
        let out = bx.run_ok(&["dark"], &[])?;
        vassert_eq!(format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)), "");
        vassert_eq!(snapshot_dir(&bx.home), before);
        Ok(TestOutcome::Pass)
    });

    // --- ContractTests ---
    let read_doc_contract = || -> Result<BTreeMap<String, BTreeMap<String, String>>, String> {
        let p = appearance_doc();
        let text = fs::read_to_string(&p).map_err(|e| format!("read {}: {e}", p.display()))?;
        contract_names(&text)
    };
    let pair_for = |contract: &BTreeMap<String, BTreeMap<String, String>>, key: &str| -> BTreeMap<String, String> {
        BTreeMap::from([
            ("light".to_string(), contract["light"][key].clone()),
            ("dark".to_string(), contract["dark"][key].clone()),
        ])
    };
    let read_nix = |env: &str, name: &str| -> Result<Result<String, String>, String> {
        let p = nix_source_path(env, name);
        if p.is_file() {
            Ok(Ok(fs::read_to_string(&p).map_err(|e| e.to_string())?))
        } else {
            require_or_skip(None, &format!("{} が無い ({env})", p.display()))
        }
    };

    suite.run("ContractTests::test_appearance_md_lists_all_themes", || -> TestResult {
        let doc = appearance_doc();
        if !doc.is_file() {
            match require_or_skip::<()>(None, &format!("{} が無い", doc.display()))? {
                Err(r) => vskip!("{r}"),
                Ok(_) => unreachable!(),
            }
        }
        let contract = read_doc_contract()?;
        let expected: BTreeSet<String> = ["gtk-theme", "icon-theme", "kvantum", "fcitx", "kdenlive-colors"]
            .into_iter()
            .map(String::from)
            .collect();
        for mode in ["light", "dark"] {
            let got: BTreeSet<String> = contract[mode].keys().cloned().collect();
            vassert_eq!(got, expected, "{mode}");
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("ContractTests::test_cli_uses_documented_theme_names", || -> TestResult {
        let bx = sandbox!();
        bx.seed_config(None)?;
        let names = read_doc_contract()?;
        for (mode, exp) in &names {
            fs::write(bx.config.join("gtk-4.0/settings.ini"), "[Settings]\n").map_err(|e| e.to_string())?;
            bx.run_ok(&[mode], &[])?;
            let gtk = RawIni::from_file_with_toplevel(&bx.config.join("gtk-4.0/settings.ini"))?;
            vassert_eq!(gtk.get("Settings", "gtk-theme-name"), Some(exp["gtk-theme"].as_str()));
            vassert_eq!(gtk.get("Settings", "gtk-icon-theme-name"), Some(exp["icon-theme"].as_str()));
            vassert_eq!(RawIni::from_file_with_toplevel(&bx.config.join("Kvantum/kvantum.kvconfig"))?.get("General", "theme"), Some(exp["kvantum"].as_str()));
            vassert_eq!(RawIni::from_file_with_toplevel(&bx.config.join("fcitx5/conf/classicui.conf"))?.get("TopLevel", "Theme"), Some(exp["fcitx"].as_str()));
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("ContractTests::test_names_match_appearance_js", || -> TestResult {
        let js_p = appearance_js();
        if !js_p.is_file() {
            match require_or_skip::<()>(None, &format!("{} が無い", js_p.display()))? {
                Err(r) => vskip!("{r}"),
                Ok(_) => unreachable!(),
            }
        }
        let text = fs::read_to_string(&js_p).map_err(|e| e.to_string())?;
        let contract = read_doc_contract()?;
        vassert_eq!(js_const_names(&text, "SHELL_THEMES")?, pair_for(&contract, "gtk-theme"));
        vassert_eq!(js_const_names(&text, "ICON_THEMES")?, pair_for(&contract, "icon-theme"));
        vassert!(text.contains("[name, 'gnome-shell', 'gnome-shell.css']"));
        vassert!(text.contains("gtkThemeName") && text.contains("./appearance-state.js"));
        vassert!(text.contains("gtkThemeName(") || text.contains("gtkThemeName ("));
        vassert!(text.contains("findDataFile('themes', [candidate, 'gtk-3.0', 'gtk.css'])"));
        vassert!(text.contains("_setName('gtk-theme', gtkName, 'themes', ['gtk-3.0', 'gtk.css']"));
        Ok(TestOutcome::Pass)
    });

    suite.run("ContractTests::test_gtk_theme_dirs", || -> TestResult {
        let text = match read_nix("RINGO_APPEARANCE_THEME_ASSETS_NIX", "theme-assets.nix")? {
            Ok(t) => t,
            Err(r) => vskip!("{r}"),
        };
        let block = nix_block(&text, "ringoGtkThemes", "theme-assets.nix")?;
        let variants = shell_for_words(&block, "variant").ok_or("no for variant loop")?;
        let template = block
            .lines()
            .find_map(|l| {
                let t = l.trim();
                let r = t.strip_prefix("name=\"")?;
                let v = r.strip_suffix('"')?;
                v.contains("$variant").then(|| v.to_string())
            })
            .ok_or("ringoGtkThemes に name= が無い")?;
        vassert!(block.contains("palette-$(echo \"$variant\" | tr 'A-Z' 'a-z').css"));
        let built: BTreeMap<String, String> = variants
            .into_iter()
            .map(|v| (v.to_ascii_lowercase(), template.replace("$variant", &v)))
            .collect();
        let expected = pair_for(&read_doc_contract()?, "gtk-theme");
        vassert_eq!(built, expected);
        let mut checked = shell_for_words(&block, "name").ok_or("no for name loop")?;
        checked.sort();
        let mut exp_vals: Vec<String> = expected.into_values().collect();
        exp_vals.sort();
        vassert_eq!(checked, exp_vals);
        Ok(TestOutcome::Pass)
    });

    suite.run("ContractTests::test_fcitx_theme_dirs", || -> TestResult {
        let text = match read_nix("RINGO_APPEARANCE_THEME_ASSETS_NIX", "theme-assets.nix")? {
            Ok(t) => t,
            Err(r) => vskip!("{r}"),
        };
        let block = nix_block(&text, "fcitxRingoTheme", "theme-assets.nix")?;
        let mut rendered = BTreeMap::new();
        for line in block.lines() {
            let t = line.trim();
            if let Some(rest) = t.strip_prefix("render_theme ${../themes/") {
                let parts: Vec<&str> = rest.split_whitespace().collect();
                if parts.len() == 2 {
                    if let Some(src) = parts[0].strip_suffix('}') {
                        rendered.insert(parts[1].to_string(), src.to_string());
                    }
                }
            }
        }
        let contract = read_doc_contract()?;
        let expected = BTreeMap::from([
            (contract["light"]["fcitx"].clone(), "fcitx5-ringo-light".to_string()),
            (contract["dark"]["fcitx"].clone(), "fcitx5-ringo".to_string()),
        ]);
        vassert_eq!(rendered, expected);
        let seed = nix_block(&text, "fcitxClassicUiConfig", "theme-assets.nix")?;
        let dark_themes: Vec<&str> = seed.lines().filter_map(|l| l.trim().strip_prefix("DarkTheme=")).collect();
        vassert_eq!(dark_themes, vec![contract["dark"]["fcitx"].as_str()]);
        let themes: Vec<&str> = seed.lines().filter_map(|l| l.trim().strip_prefix("Theme=")).collect();
        vassert_eq!(themes.len(), 1);
        vassert!(themes[0] == contract["light"]["fcitx"] || themes[0] == contract["dark"]["fcitx"]);
        Ok(TestOutcome::Pass)
    });

    suite.run("ContractTests::test_fcitx_flatpak_copies", || -> TestResult {
        let text = match read_nix("RINGO_APPEARANCE_APPLY_NIX", "apply.nix")? {
            Ok(t) => t,
            Err(r) => vskip!("{r}"),
        };
        let copied: BTreeSet<String> = shell_for_words(&text, "fcitx_theme")
            .ok_or("apply.nix に fcitx_theme ループが無い")?
            .into_iter()
            .collect();
        let exp: BTreeSet<String> = pair_for(&read_doc_contract()?, "fcitx").into_values().collect();
        vassert!(exp.is_subset(&copied));
        Ok(TestOutcome::Pass)
    });

    suite.run("ContractTests::test_gtk_theme_links", || -> TestResult {
        let text = match read_nix("RINGO_APPEARANCE_APPLY_NIX", "apply.nix")? {
            Ok(t) => t,
            Err(r) => vskip!("{r}"),
        };
        let start = text.find("macos_gtk_themes=(").ok_or("apply.nix に macos_gtk_themes が無い")? + "macos_gtk_themes=(".len();
        let end = text[start..].find(')').ok_or("macos_gtk_themes が閉じていない")?;
        let got: BTreeSet<String> = text[start..start + end].split_whitespace().map(str::to_string).collect();
        let exp: BTreeSet<String> = pair_for(&read_doc_contract()?, "gtk-theme").into_values().collect();
        vassert!(exp.is_subset(&got));
        Ok(TestOutcome::Pass)
    });

    suite.run("ContractTests::test_kvantum_dirs", || -> TestResult {
        let ta_text = match read_nix("RINGO_APPEARANCE_THEME_ASSETS_NIX", "theme-assets.nix")? {
            Ok(t) => t,
            Err(r) => vskip!("{r}"),
        };
        let block = nix_block(&ta_text, "kvantumRingo", "theme-assets.nix")?;
        let mut built = BTreeMap::new();
        for mode in ["light", "dark"] {
            let pref = format!("{mode}_dir=\"$out/share/Kvantum/");
            let vals: Vec<String> = block
                .lines()
                .filter_map(|l| l.trim().strip_prefix(&pref)?.strip_suffix('"').map(str::to_string))
                .collect();
            vassert_eq!(vals.len(), 1);
            built.insert(mode.to_string(), vals[0].clone());
        }
        let kv_names = pair_for(&read_doc_contract()?, "kvantum");
        vassert_eq!(built, kv_names);
        let seed = nix_block(&ta_text, "kvantumConfig", "theme-assets.nix")?;
        let seed_theme = seed.lines().find_map(|l| l.trim().strip_prefix("theme=")).ok_or("no theme= in kvantumConfig")?;
        vassert!(kv_names.values().any(|v| v == seed_theme));

        let ap_text = match read_nix("RINGO_APPEARANCE_APPLY_NIX", "apply.nix")? {
            Ok(t) => t,
            Err(r) => vskip!("{r}"),
        };
        let fstart = ap_text.find("install_macos_qt_theme() {\n").ok_or("apply.nix に install_macos_qt_theme が無い")?;
        let body = &ap_text[fstart..];
        let installed: BTreeSet<String> = shell_for_words(body, "theme")
            .ok_or("install_macos_qt_theme に for theme が無い")?
            .into_iter()
            .collect();
        let exp: BTreeSet<String> = kv_names.into_values().collect();
        vassert!(exp.is_subset(&installed));
        vassert!(body.contains("share/Kvantum/\"$theme/$theme\".kvconfig"));
        Ok(TestOutcome::Pass)
    });

    suite.run("ContractTests::test_kdenlive_color_scheme_files", || -> TestResult {
        let dir = themes_dir().join("kde-colors");
        if !dir.is_dir() {
            match require_or_skip::<()>(None, &format!("{} が無い", dir.display()))? {
                Err(r) => vskip!("{r}"),
                Ok(_) => unreachable!(),
            }
        }
        let names = pair_for(&read_doc_contract()?, "kdenlive-colors");
        let mut stems: Vec<String> = fs::read_dir(&dir)
            .map_err(|e| e.to_string())?
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("colors"))
            .filter_map(|e| e.path().file_stem().map(|s| s.to_string_lossy().into_owned()))
            .collect();
        stems.sort();
        let mut exp_vals: Vec<String> = names.values().cloned().collect();
        exp_vals.sort();
        vassert_eq!(stems, exp_vals);
        for name in &exp_vals {
            vassert_eq!(
                RawIni::from_file_with_toplevel(&dir.join(format!("{name}.colors")))?.get("General", "ColorScheme"),
                Some(name.as_str())
            );
        }
        let ta_text = match read_nix("RINGO_APPEARANCE_THEME_ASSETS_NIX", "theme-assets.nix")? {
            Ok(t) => t,
            Err(r) => vskip!("{r}"),
        };
        let block = nix_block(&ta_text, "kdeColorSchemes", "theme-assets.nix")?;
        vassert!(block.contains("\"$out/share/color-schemes\""));
        let mut listed = shell_for_words(&block, "scheme").ok_or("no for scheme loop")?;
        listed.sort();
        vassert_eq!(listed, exp_vals);
        let ap_text = match read_nix("RINGO_APPEARANCE_APPLY_NIX", "apply.nix")? {
            Ok(t) => t,
            Err(r) => vskip!("{r}"),
        };
        vassert!(ap_text.contains("${assets.kdeColorSchemes}/share/color-schemes"));
        vassert!(ap_text.contains("\"$data_home/color-schemes\""));
        vassert!(ap_text.lines().any(|l| l.trim() == "add_flatpak_global_filesystem xdg-data/color-schemes:ro"));
        Ok(TestOutcome::Pass)
    });

    // --- KdeColorSchemeTests ---
    const KDE_COLOR_SETS: &[&str] = &[
        "Colors:Button",
        "Colors:Complementary",
        "Colors:Header",
        "Colors:Header][Inactive",
        "Colors:Selection",
        "Colors:Selection][Inactive",
        "Colors:Tooltip",
        "Colors:View",
        "Colors:Window",
    ];
    const KDE_COLOR_KEYS: &[&str] = &[
        "BackgroundAlternate",
        "BackgroundNormal",
        "DecorationFocus",
        "DecorationHover",
        "ForegroundActive",
        "ForegroundInactive",
        "ForegroundLink",
        "ForegroundNegative",
        "ForegroundNeutral",
        "ForegroundNormal",
        "ForegroundPositive",
        "ForegroundVisited",
    ];
    let load_kde_schemes = || -> Result<Result<BTreeMap<String, RawIni>, String>, String> {
        let dir = themes_dir().join("kde-colors");
        if !dir.is_dir() {
            return require_or_skip(None, &format!("{} が無い", dir.display()));
        }
        let contract = read_doc_contract()?;
        let mut map = BTreeMap::new();
        for mode in ["light", "dark"] {
            let name = &contract[mode]["kdenlive-colors"];
            map.insert(mode.to_string(), RawIni::from_file_with_toplevel(&dir.join(format!("{name}.colors")))?);
        }
        Ok(Ok(map))
    };

    suite.run("KdeColorSchemeTests::test_every_colour_set_is_complete", || -> TestResult {
        let schemes = match load_kde_schemes()? { Ok(s) => s, Err(r) => vskip!("{r}") };
        for (mode, scheme) in &schemes {
            for &sec in KDE_COLOR_SETS {
                for &key in KDE_COLOR_KEYS {
                    parse_rgb_triple(scheme.get(sec, key)).map_err(|e| format!("{mode}/{sec}/{key}: {e}"))?;
                }
            }
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("KdeColorSchemeTests::test_light_and_dark_have_the_same_shape", || -> TestResult {
        let schemes = match load_kde_schemes()? { Ok(s) => s, Err(r) => vskip!("{r}") };
        let shape = |ini: &RawIni| -> Vec<(String, Vec<String>)> {
            ini.sections()
                .iter()
                .map(|s| (s.clone(), ini.options(s).into_iter().map(String::from).collect()))
                .collect()
        };
        vassert_eq!(shape(&schemes["light"]), shape(&schemes["dark"]));
        Ok(TestOutcome::Pass)
    });

    suite.run("KdeColorSchemeTests::test_text_is_readable", || -> TestResult {
        let schemes = match load_kde_schemes()? { Ok(s) => s, Err(r) => vskip!("{r}") };
        for (mode, scheme) in &schemes {
            for &sec in KDE_COLOR_SETS {
                let bg = parse_rgb_triple(scheme.get(sec, "BackgroundNormal"))?;
                let fg = parse_rgb_triple(scheme.get(sec, "ForegroundNormal"))?;
                let fgi = parse_rgb_triple(scheme.get(sec, "ForegroundInactive"))?;
                vassert!(wcag_contrast(fg, bg) >= 4.5, "{mode}/{sec} normal contrast");
                vassert!(wcag_contrast(fgi, bg) >= 3.0, "{mode}/{sec} inactive contrast");
            }
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("KdeColorSchemeTests::test_backgrounds_are_neutral_grey", || -> TestResult {
        let schemes = match load_kde_schemes()? { Ok(s) => s, Err(r) => vskip!("{r}") };
        for (mode, scheme) in &schemes {
            for sec in ["Colors:View", "Colors:Window", "Colors:Button", "Colors:Header"] {
                for key in ["BackgroundNormal", "BackgroundAlternate"] {
                    let (r, g, b) = parse_rgb_triple(scheme.get(sec, key))?;
                    let spread = r.max(g).max(b) - r.min(g).min(b);
                    vassert!(spread <= 2, "{mode}/{sec}/{key} spread={spread}");
                }
            }
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("KdeColorSchemeTests::test_inactive_selection_is_grey", || -> TestResult {
        let schemes = match load_kde_schemes()? { Ok(s) => s, Err(r) => vskip!("{r}") };
        for (mode, scheme) in &schemes {
            vassert_eq!(scheme.get("ColorEffects:Inactive", "ChangeSelectionColor"), Some("false"));
            let (r, g, b) = parse_rgb_triple(scheme.get("Colors:Selection][Inactive", "BackgroundNormal"))?;
            vassert_eq!(r.max(g).max(b) - r.min(g).min(b), 0, "{mode}");
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("KdeColorSchemeTests::test_selection_outline_is_yellow", || -> TestResult {
        let schemes = match load_kde_schemes()? { Ok(s) => s, Err(r) => vskip!("{r}") };
        for (mode, scheme) in &schemes {
            let (r, g, b) = parse_rgb_triple(scheme.get("Colors:Complementary", "ForegroundNeutral"))?;
            vassert_eq!((r, b), (255, 0), "{mode}");
            vassert!(g >= 200, "{mode} g={g}");
        }
        Ok(TestOutcome::Pass)
    });

    // --- FcitxLightThemeTests ---
    const COLOUR_KEYS: &[(&str, &str)] = &[
        ("InputPanel", "NormalColor"),
        ("InputPanel", "HighlightCandidateColor"),
        ("InputPanel", "HighlightColor"),
        ("InputPanel", "HighlightBackgroundColor"),
        ("InputPanel", "HighlightCandidateLabelColor"),
        ("InputPanel", "CandidateCommentColor"),
        ("InputPanel", "HighlightCandidateCommentColor"),
        ("Menu", "NormalColor"),
        ("Menu", "HighlightCandidateColor"),
        ("Menu/Separator", "Color"),
    ];
    let theme_keys_map = |p: &Path| -> Result<BTreeMap<(String, String), String>, String> {
        let ini = RawIni::from_file_with_toplevel(p)?;
        let mut out = BTreeMap::new();
        for s in ini.sections() {
            for (k, v) in ini.items(s) {
                out.insert((s.clone(), k.to_string()), v.to_string());
            }
        }
        Ok(out)
    };
    let dark_fcitx_dir = themes_dir().join("fcitx5-ringo");
    let light_fcitx_dir = themes_dir().join("fcitx5-ringo-light");
    let ensure_fcitx = || -> Result<Result<(), String>, String> {
        if light_fcitx_dir.is_dir() {
            Ok(Ok(()))
        } else {
            require_or_skip(None, &format!("{} が無い", light_fcitx_dir.display()))
        }
    };

    suite.run("FcitxLightThemeTests::test_same_files", || -> TestResult {
        if let Err(r) = ensure_fcitx()? { vskip!("{r}"); }
        let list = |d: &Path| -> Result<Vec<String>, String> {
            let mut v: Vec<String> = fs::read_dir(d).map_err(|e| e.to_string())?
                .filter_map(|e| e.ok().map(|x| x.file_name().to_string_lossy().into_owned()))
                .collect();
            v.sort();
            Ok(v)
        };
        vassert_eq!(list(&light_fcitx_dir)?, list(&dark_fcitx_dir)?);
        Ok(TestOutcome::Pass)
    });

    suite.run("FcitxLightThemeTests::test_geometry_matches_dark", || -> TestResult {
        if let Err(r) = ensure_fcitx()? { vskip!("{r}"); }
        let dark = theme_keys_map(&dark_fcitx_dir.join("theme.conf"))?;
        let light = theme_keys_map(&light_fcitx_dir.join("theme.conf"))?;
        let dark_only: BTreeSet<_> = dark.keys().filter(|k| !light.contains_key(*k)).cloned().collect();
        let exp_dark_only: BTreeSet<_> = dark.keys().filter(|(s, _)| s == "AccentColorField").cloned().collect();
        vassert_eq!(dark_only, exp_dark_only);
        vassert!(light.keys().all(|k| dark.contains_key(k)));
        for (k, v) in &dark {
            if k.0 == "Metadata" || k.0 == "AccentColorField" || COLOUR_KEYS.contains(&(k.0.as_str(), k.1.as_str())) {
                continue;
            }
            vassert_eq!(light.get(k), Some(v), "{k:?}");
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("FcitxLightThemeTests::test_light_ignores_accent_colour", || -> TestResult {
        if let Err(r) = ensure_fcitx()? { vskip!("{r}"); }
        vassert!(!RawIni::from_file_with_toplevel(&light_fcitx_dir.join("theme.conf"))?.has_section("AccentColorField"));
        vassert!(RawIni::from_file_with_toplevel(&dark_fcitx_dir.join("theme.conf"))?.has_section("AccentColorField"));
        Ok(TestOutcome::Pass)
    });

    suite.run("FcitxLightThemeTests::test_metadata", || -> TestResult {
        if let Err(r) = ensure_fcitx()? { vskip!("{r}"); }
        let light = theme_keys_map(&light_fcitx_dir.join("theme.conf"))?;
        let dark = theme_keys_map(&dark_fcitx_dir.join("theme.conf"))?;
        vassert_eq!(light.get(&("Metadata".into(), "Name".into())).map(String::as_str), Some("macOS Glass Light"));
        vassert_eq!(dark.get(&("Metadata".into(), "Name".into())).map(String::as_str), Some("macOS Glass"));
        Ok(TestOutcome::Pass)
    });

    suite.run("FcitxLightThemeTests::test_colours_follow_appearance_table", || -> TestResult {
        if let Err(r) = ensure_fcitx()? { vskip!("{r}"); }
        let light = theme_keys_map(&light_fcitx_dir.join("theme.conf"))?;
        vassert_eq!(light.get(&("InputPanel".into(), "NormalColor".into())).map(String::as_str), Some("#000000d9"));
        vassert_eq!(light.get(&("Menu".into(), "NormalColor".into())).map(String::as_str), Some("#000000d9"));
        vassert_eq!(light.get(&("InputPanel".into(), "HighlightBackgroundColor".into())).map(String::as_str), Some("#0088ff"));
        vassert_eq!(light.get(&("InputPanel".into(), "HighlightCandidateColor".into())).map(String::as_str), Some("#ffffff"));
        for (k, v) in &light {
            if COLOUR_KEYS.contains(&(k.0.as_str(), k.1.as_str())) {
                vassert!(is_hex_6_or_8(v), "{k:?}: {v}");
            }
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("FcitxLightThemeTests::test_svg_canvas_matches_dark", || -> TestResult {
        if let Err(r) = ensure_fcitx()? { vskip!("{r}"); }
        for e in fs::read_dir(&dark_fcitx_dir).map_err(|e| e.to_string())?.filter_map(|x| x.ok()) {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) != Some("svg") {
                continue;
            }
            let d_xml = fs::read_to_string(&p).map_err(|e| e.to_string())?;
            let l_xml = fs::read_to_string(light_fcitx_dir.join(e.file_name())).map_err(|e| e.to_string())?;
            let dd = roxmltree::Document::parse(&d_xml).map_err(|e| e.to_string())?;
            let ld = roxmltree::Document::parse(&l_xml).map_err(|e| e.to_string())?;
            for attr in ["width", "height", "viewBox"] {
                vassert_eq!(ld.root_element().attribute(attr), dd.root_element().attribute(attr), "{:?}/{attr}", e.file_name());
            }
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("FcitxLightThemeTests::test_light_svgs_are_not_the_dark_ones", || -> TestResult {
        if let Err(r) = ensure_fcitx()? { vskip!("{r}"); }
        for e in fs::read_dir(&dark_fcitx_dir).map_err(|e| e.to_string())?.filter_map(|x| x.ok()) {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) != Some("svg") {
                continue;
            }
            let db = fs::read(&p).map_err(|e| e.to_string())?;
            let lb = fs::read(light_fcitx_dir.join(e.file_name())).map_err(|e| e.to_string())?;
            if db == lb {
                vfail!("{} matches dark SVG identically", e.file_name().to_string_lossy());
            }
        }
        Ok(TestOutcome::Pass)
    });

    suite.finish()
}
