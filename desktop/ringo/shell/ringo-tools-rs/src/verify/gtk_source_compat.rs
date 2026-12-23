//! Native Rust port of `desktop/ringo/ui/tests/test_gtk_source_compat.py`.

use std::fs;
use std::path::Path;
use std::process::Command;

use crate::verify::{ScopedTempDir, Suite, TestOutcome, TestResult, light_rgb, native_rgb, readable_rgb, rgb_to_hex};
use crate::{vassert, vassert_eq};

fn build_tool() -> String {
    std::env::var("RINGO_BUILD_TOOL").unwrap_or_else(|_| "ringo-build-tool".to_string())
}

fn palette(accent: &str, mode: &str) -> ((u8, u8, u8), (u8, u8, u8)) {
    let n = native_rgb(accent);
    if mode == "light" {
        (light_rgb(n), (0x1c, 0x1c, 0x1e))
    } else {
        (n, (0xff, 0xff, 0xff))
    }
}

fn create_gresource(tmp: &Path, target: &Path, prefix: &str, css: &str) -> Result<(), String> {
    let xml = tmp.join("temp.gresource.xml");
    fs::write(
        &xml,
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<gresources>\n  <gresource prefix=\"{prefix}\">\n    <file>gtk.css</file>\n  </gresource>\n</gresources>\n"
        ),
    )
    .map_err(|e| format!("write gresource.xml: {e}"))?;
    fs::write(tmp.join("gtk.css"), css).map_err(|e| format!("write gtk.css: {e}"))?;
    let status = Command::new("glib-compile-resources")
        .arg(&xml)
        .arg("--sourcedir")
        .arg(tmp)
        .arg("--target")
        .arg(target)
        .status()
        .map_err(|e| format!("spawn glib-compile-resources: {e}"))?;
    vassert!(status.success(), "glib-compile-resources failed");
    Ok(())
}

fn create_theme_source(tmp: &Path, src_root: &Path, variant: &str, include_gtk2: bool) -> Result<std::path::PathBuf, String> {
    let base = src_root.join(variant);
    fs::create_dir_all(&base).map_err(|e| format!("mkdir {}: {e}", base.display()))?;
    for ver in ["gtk-3.0", "gtk-4.0"] {
        let vd = base.join(ver);
        fs::create_dir_all(&vd).map_err(|e| format!("mkdir {}: {e}", vd.display()))?;
        fs::write(vd.join("gtk.css"), "@import url(\"resource:///org/gnome/theme/gtk.css\");")
            .map_err(|e| format!("write gtk.css: {e}"))?;
        create_gresource(tmp, &vd.join("gtk.gresource"), "/org/gnome/theme", "@define-color test_accent #3584e4;")?;
    }
    fs::write(
        base.join("index.theme"),
        format!(
            "[Desktop Entry]\nType=X-GNOME-Metatheme\nName={variant}\nComment=Test theme\nEncoding=UTF-8\n\n[X-GNOME-Metatheme]\nGtkTheme={variant}\n"
        ),
    )
    .map_err(|e| format!("write index.theme: {e}"))?;
    if include_gtk2 {
        let g2 = base.join("gtk-2.0");
        fs::create_dir_all(&g2).map_err(|e| format!("mkdir gtk-2.0: {e}"))?;
        fs::write(
            g2.join("gtkrc"),
            "style \"default\" {\n  bg[NORMAL] = \"#ffffff\"\n  fg[NORMAL] = \"#000000\"\n}\nwidget_class \"*\" style \"default\"\nstyle \"selection\" {\n  selected_bg_color: #3584e4\n  selected_fg_color: #ffffff\n  link_color: #3584e4\n}\n",
        )
        .map_err(|e| format!("write gtkrc: {e}"))?;
    }
    Ok(base)
}

fn run_gen_gtk(src_root: &Path, out_root: &Path, accent: &str, mode: &str) -> Result<std::process::Output, String> {
    Command::new(build_tool())
        .args(["accent-assets-gtk"])
        .arg(src_root)
        .arg(out_root)
        .args([accent, mode])
        .output()
        .map_err(|e| format!("spawn ringo-build-tool: {e}"))
}

fn mk_dirs() -> Result<(ScopedTempDir, std::path::PathBuf, std::path::PathBuf), String> {
    let td = ScopedTempDir::new("gtk-source-compat-")?;
    let src = td.path().join("src");
    let out = td.path().join("out");
    fs::create_dir_all(&src).map_err(|e| format!("mkdir src: {e}"))?;
    fs::create_dir_all(&out).map_err(|e| format!("mkdir out: {e}"))?;
    Ok((td, src, out))
}

pub fn run() -> i32 {
    let mut suite = Suite::new("gtk_source_compat");

    suite.run("test_without_gtk2", || -> TestResult {
        let (td, src, out) = mk_dirs()?;
        create_theme_source(td.path(), &src, "Ringo-Light", false)?;
        let r = run_gen_gtk(&src, &out, "purple", "light")?;
        vassert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        let theme_name = String::from_utf8_lossy(&r.stdout).trim().to_string();
        let out_theme = out.join("themes").join(theme_name);
        for ver in ["gtk-3.0", "gtk-4.0"] {
            vassert!(out_theme.join(ver).join("gtk.css").exists());
            vassert!(out_theme.join(ver).join("gtk-dark.css").exists());
            vassert!(out_theme.join(ver).join("gtk.gresource").exists());
        }
        vassert!(!out_theme.join("gtk-2.0").exists());
        Ok(TestOutcome::Pass)
    });

    suite.run("test_with_gtk2", || -> TestResult {
        let (td, src, out) = mk_dirs()?;
        create_theme_source(td.path(), &src, "Ringo-Light", true)?;
        let r = run_gen_gtk(&src, &out, "purple", "light")?;
        vassert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        let theme_name = String::from_utf8_lossy(&r.stdout).trim().to_string();
        let content = fs::read_to_string(out.join("themes").join(theme_name).join("gtk-2.0/gtkrc"))
            .map_err(|e| format!("read gtkrc: {e}"))?;
        let (fill, fg) = palette("purple", "light");
        let ra = readable_rgb(native_rgb("purple"), "light");
        vassert!(content.contains(&format!("selected_bg_color: {}", rgb_to_hex(fill))));
        vassert!(content.contains(&format!("selected_fg_color: {}", rgb_to_hex(fg))));
        vassert!(content.contains(&format!("link_color: {}", rgb_to_hex(ra))));
        Ok(TestOutcome::Pass)
    });

    suite.run("test_missing_required_file", || -> TestResult {
        let (td, src, out) = mk_dirs()?;
        let base = create_theme_source(td.path(), &src, "Ringo-Light", false)?;
        for req in [
            "gtk-3.0/gtk.css",
            "gtk-3.0/gtk.gresource",
            "gtk-4.0/gtk.css",
            "gtk-4.0/gtk.gresource",
        ] {
            let p = base.join(req);
            fs::remove_file(&p).map_err(|e| format!("unlink {req}: {e}"))?;
            let r = run_gen_gtk(&src, &out, "purple", "light")?;
            vassert!(!r.status.success(), "expected failure when missing {req}");
            if req.ends_with(".gresource") {
                create_gresource(td.path(), &p, "/org/gnome/theme", "/* test */")?;
            } else {
                fs::write(&p, "@import url(\"resource:///org/gnome/theme/gtk.css\");")
                    .map_err(|e| format!("restore {req}: {e}"))?;
            }
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("test_gtk2_dir_without_gtkrc", || -> TestResult {
        let (td, src, out) = mk_dirs()?;
        let base = create_theme_source(td.path(), &src, "Ringo-Light", false)?;
        fs::create_dir_all(base.join("gtk-2.0")).map_err(|e| format!("mkdir gtk-2.0: {e}"))?;
        let r = run_gen_gtk(&src, &out, "purple", "light")?;
        vassert!(!r.status.success());
        Ok(TestOutcome::Pass)
    });

    suite.run("test_invalid_gresource_entry", || -> TestResult {
        let (td, src, out) = mk_dirs()?;
        for ver in ["gtk-3.0", "gtk-4.0"] {
            let base = create_theme_source(td.path(), &src, "Ringo-Light", false)?;
            create_gresource(td.path(), &base.join(ver).join("gtk.gresource"), "/wrong/prefix", "/* test */")?;
            let r = run_gen_gtk(&src, &out, "purple", "light")?;
            vassert!(!r.status.success(), "expected failure for invalid gresource in {ver}");
            fs::remove_dir_all(&base).map_err(|e| format!("rm base: {e}"))?;
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("test_dark_mode_without_gtk2", || -> TestResult {
        let (td, src, out) = mk_dirs()?;
        create_theme_source(td.path(), &src, "Ringo-Dark", false)?;
        let r = run_gen_gtk(&src, &out, "purple", "dark")?;
        vassert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        let theme_name = String::from_utf8_lossy(&r.stdout).trim().to_string();
        let out_theme = out.join("themes").join(theme_name);
        vassert!(!out_theme.join("gtk-2.0").exists());
        for ver in ["gtk-3.0", "gtk-4.0"] {
            vassert!(out_theme.join(ver).join("gtk.css").exists());
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("test_dark_mode_with_gtk2", || -> TestResult {
        let (td, src, out) = mk_dirs()?;
        create_theme_source(td.path(), &src, "Ringo-Dark", true)?;
        let r = run_gen_gtk(&src, &out, "purple", "dark")?;
        vassert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        let theme_name = String::from_utf8_lossy(&r.stdout).trim().to_string();
        let content = fs::read_to_string(out.join("themes").join(theme_name).join("gtk-2.0/gtkrc"))
            .map_err(|e| format!("read gtkrc: {e}"))?;
        let (fill, fg) = palette("purple", "dark");
        let ra = readable_rgb(native_rgb("purple"), "dark");
        vassert!(content.contains(&format!("selected_bg_color: {}", rgb_to_hex(fill))));
        vassert!(content.contains(&format!("selected_fg_color: {}", rgb_to_hex(fg))));
        vassert!(content.contains(&format!("link_color: {}", rgb_to_hex(ra))));
        vassert_eq!(content.contains("selected_bg_color"), true);
        Ok(TestOutcome::Pass)
    });

    suite.finish()
}
