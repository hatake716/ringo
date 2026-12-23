//! Native Rust port of `desktop/ringo/ui/tests/test_gtk4_settings_ini.py`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::verify::{ScopedTempDir, Suite, TestOutcome, TestResult, find_binary, write_file_mkdir};
use crate::{vassert, vassert_eq, vskip};

const SEED: &str = "\
[Settings]
gtk-cursor-theme-name=WhiteSur-cursors
gtk-cursor-theme-size=24
gtk-decoration-layout=close,minimize,maximize:
gtk-enable-animations=true
gtk-font-name=Geist 11
gtk-icon-theme-name=Ringo-Icons-Dark
gtk-theme-name=WhiteSur-Dark
";

const USER_CSS: &str = "\
window { color: rgb(0, 0, 255); }
@media (prefers-color-scheme: dark) {
  window { color: rgb(255, 0, 0); }
}
";

fn resolve_probe(tmp: &Path) -> Result<PathBuf, String> {
    if let Ok(p) = std::env::var("RINGO_GTK4_SETTINGS_PROBE") {
        if !p.is_empty() && Path::new(&p).is_file() {
            return Ok(PathBuf::from(p));
        }
    }
    let src = Path::new("desktop/ringo/ui/tests/gtk4_settings_probe.c");
    if !src.is_file() {
        return Err("RINGO_GTK4_SETTINGS_PROBE not set and desktop/ringo/ui/tests/gtk4_settings_probe.c not found".to_string());
    }
    let flags_out = Command::new("pkg-config")
        .args(["--cflags", "--libs", "gtk4"])
        .output()
        .map_err(|e| format!("spawn pkg-config: {e}"))?;
    if !flags_out.status.success() {
        return Err(format!("pkg-config gtk4 failed: {}", String::from_utf8_lossy(&flags_out.stderr)));
    }
    let flags: Vec<String> = String::from_utf8_lossy(&flags_out.stdout)
        .split_whitespace()
        .map(str::to_string)
        .collect();
    let out_bin = tmp.join("gtk4-settings-probe");
    let cc_out = Command::new("cc")
        .arg(src)
        .args(&flags)
        .arg("-o")
        .arg(&out_bin)
        .output()
        .map_err(|e| format!("spawn cc: {e}"))?;
    if !cc_out.status.success() {
        return Err(format!("cc gtk4_settings_probe failed: {}", String::from_utf8_lossy(&cc_out.stderr)));
    }
    Ok(out_bin)
}

fn run_helper(helper: &Path, home: &Path, config: &Path, state: &Path, empty_bin: &Path, mode: &str) -> Result<(), String> {
    let out = Command::new(helper)
        .arg(mode)
        .env_clear()
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", config)
        .env("XDG_STATE_HOME", state)
        .env("PATH", empty_bin)
        .env("LANG", "C.UTF-8")
        .output()
        .map_err(|e| format!("spawn {}: {e}", helper.display()))?;
    vassert!(
        out.status.success(),
        "helper failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    vassert_eq!(String::from_utf8_lossy(&out.stderr), "");
    Ok(())
}

fn run_probe(probe: &Path, home: &Path, config: &Path) -> Result<(serde_json::Value, String), String> {
    let out = Command::new(probe)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", config)
        .env("GDK_BACKEND", "x11")
        .env("GSETTINGS_BACKEND", "memory")
        .env_remove("GTK_THEME")
        .output()
        .map_err(|e| format!("spawn {}: {e}", probe.display()))?;
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    vassert!(out.status.success(), "probe failed: {stderr}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let last = stdout.trim().lines().last().unwrap_or("");
    let val: serde_json::Value = serde_json::from_str(last)
        .map_err(|e| format!("parse probe json {last:?}: {e}"))?;
    Ok((val, stderr))
}

pub fn run() -> i32 {
    let strict = std::env::var("RINGO_GTK4_SETTINGS_STRICT").is_ok_and(|v| v == "1");
    let mut suite = Suite::new("gtk4_settings_ini");

    let check_env = || -> Result<Option<(PathBuf, ScopedTempDir, PathBuf)>, String> {
        let Some(helper) = find_binary("RINGO_APPEARANCE_APPLY", "ringo-appearance-apply") else {
            if strict {
                return Err("ringo-appearance-apply が PATH に無い".to_string());
            }
            return Ok(None);
        };
        let has_display = std::env::var("DISPLAY").is_ok_and(|v| !v.is_empty());
        let is_x11 = std::env::var("GDK_BACKEND").is_ok_and(|v| v == "x11");
        if !has_display || !is_x11 {
            if strict {
                return Err("X11 のディスプレイ (Xvfb) と GDK_BACKEND=x11 が要る".to_string());
            }
            return Ok(None);
        }
        let td = ScopedTempDir::new("gtk4-probe-bin-")?;
        let probe = resolve_probe(td.path())?;
        Ok(Some((helper, td, probe)))
    };

    let ctx = match check_env() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("FAIL: gtk4_settings_ini setup — {e}");
            return 1;
        }
    };

    suite.run("test_helper_value_reaches_gtk_and_user_css", || -> TestResult {
        let Some((ref helper, _, ref probe)) = ctx else {
            vskip!("X11 display (Xvfb), GDK_BACKEND=x11, or ringo-appearance-apply unavailable");
        };
        let td = ScopedTempDir::new("gtk4-settings-ini-")?;
        let home = td.path().join("home");
        let config = home.join(".config");
        let state = td.path().join("state");
        let empty_bin = td.path().join("bin");
        fs::create_dir_all(config.join("gtk-4.0")).map_err(|e| e.to_string())?;
        fs::create_dir_all(&state).map_err(|e| e.to_string())?;
        fs::create_dir_all(&empty_bin).map_err(|e| e.to_string())?;
        write_file_mkdir(&config.join("gtk-4.0/settings.ini"), SEED.as_bytes())?;
        write_file_mkdir(&config.join("gtk-4.0/gtk.css"), USER_CSS.as_bytes())?;

        for (mode, red, blue) in [("light", 0.0, 1.0), ("dark", 1.0, 0.0)] {
            run_helper(helper, &home, &config, &state, &empty_bin, mode)?;
            let ini = fs::read_to_string(config.join("gtk-4.0/settings.ini")).map_err(|e| e.to_string())?;
            vassert!(ini.contains(&format!("gtk-interface-color-scheme={mode}\n")));
            let (res, stderr) = run_probe(probe, &home, &config)?;
            vassert_eq!(res["scheme"].as_str(), Some(mode));
            vassert_eq!(res["red"].as_f64(), Some(red));
            vassert_eq!(res["blue"].as_f64(), Some(blue));
            vassert!(!stderr.contains("settings.ini"), "unexpected settings.ini warning: {stderr}");
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("test_without_the_key_dark_falls_to_the_light_branch", || -> TestResult {
        let Some((_, _, ref probe)) = ctx else {
            vskip!("X11 display (Xvfb), GDK_BACKEND=x11, or ringo-appearance-apply unavailable");
        };
        let td = ScopedTempDir::new("gtk4-settings-ini-")?;
        let home = td.path().join("home");
        let config = home.join(".config");
        fs::create_dir_all(config.join("gtk-4.0")).map_err(|e| e.to_string())?;
        write_file_mkdir(&config.join("gtk-4.0/settings.ini"), SEED.as_bytes())?;
        write_file_mkdir(&config.join("gtk-4.0/gtk.css"), USER_CSS.as_bytes())?;

        let (res, stderr) = run_probe(probe, &home, &config)?;
        vassert_eq!(res["scheme"].as_str(), Some("unsupported"));
        vassert_eq!(res["red"].as_f64(), Some(0.0));
        vassert_eq!(res["blue"].as_f64(), Some(1.0));
        vassert!(!stderr.contains("settings.ini"), "unexpected settings.ini warning: {stderr}");
        Ok(TestOutcome::Pass)
    });

    suite.finish()
}
