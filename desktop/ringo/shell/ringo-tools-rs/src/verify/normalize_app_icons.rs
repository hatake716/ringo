//! Native Rust port of `desktop/ringo/ui/tests/test_normalize_app_icons.py`.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use image::{ImageFormat, Rgba, RgbaImage};

use crate::verify::{ScopedTempDir, Suite, TestOutcome, TestResult, find_binary, write_file_mkdir};
use crate::{vassert, vassert_eq};

struct Fixture {
    binary: PathBuf,
    _td: ScopedTempDir,
    apps: PathBuf,
    icons: PathBuf,
    pixmaps: PathBuf,
    out: PathBuf,
    state: PathBuf,
}

impl Fixture {
    fn new(binary: &Path) -> Result<Self, String> {
        let td = ScopedTempDir::new("norm-icons-test-")?;
        let root = td.path();
        let apps = root.join("applications");
        let icons = root.join("icons");
        let pixmaps = root.join("pixmaps");
        let out = root.join("out/Ringo-Icons-Normalized");
        let state = root.join("state/normalized.json");
        fs::create_dir_all(&apps).map_err(|e| format!("mkdir apps: {e}"))?;
        fs::create_dir_all(icons.join("hicolor")).map_err(|e| format!("mkdir hicolor: {e}"))?;
        fs::create_dir_all(&pixmaps).map_err(|e| format!("mkdir pixmaps: {e}"))?;
        Ok(Self {
            binary: binary.to_path_buf(),
            _td: td,
            apps,
            icons,
            pixmaps,
            out,
            state,
        })
    }

    fn run_bin(&self) -> Result<serde_json::Value, String> {
        let out = Command::new(&self.binary)
            .args([
                "--desktop-dirs",
                &self.apps.to_string_lossy(),
                "--icon-dirs",
                &self.icons.to_string_lossy(),
                "--pixmap-dirs",
                &self.pixmaps.to_string_lossy(),
                "--primary-themes",
                "Ringo-Icons-Base-Dark,Ringo-Icons-Base-Light",
                "--output",
                &self.out.to_string_lossy(),
                "--state-file",
                &self.state.to_string_lossy(),
                "--json-stats",
            ])
            .output()
            .map_err(|e| format!("spawn {}: {e}", self.binary.display()))?;
        vassert!(
            out.status.success(),
            "normalize-app-icons failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).map_err(|e| format!("parse json stats: {e}"))
    }
}

fn write_desktop(apps: &Path, desktop_id: &str, icon_name: &str) -> Result<PathBuf, String> {
    let p = apps.join(desktop_id);
    let text = format!(
        "[Desktop Entry]\nType=Application\nName={desktop_id}\nExec={icon_name}\nIcon={icon_name}\n"
    );
    write_file_mkdir(&p, text.as_bytes())?;
    Ok(p)
}

fn write_squircle_svg(path: &Path, start: u32, size: u32, rx: u32) -> Result<(), String> {
    let svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"256\" height=\"256\" viewBox=\"0 0 256 256\"><rect x=\"{start}\" y=\"{start}\" width=\"{size}\" height=\"{size}\" rx=\"{rx}\" fill=\"#3584e4\"/></svg>\n"
    );
    write_file_mkdir(path, svg.as_bytes())
}

fn write_squircle_png(path: &Path, size: u32, pad: u32, radius: u32) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    let mut img = RgbaImage::from_pixel(size, size, Rgba([0, 0, 0, 0]));
    let x0 = pad as f64;
    let y0 = pad as f64;
    let x1 = (size - 1 - pad) as f64;
    let y1 = (size - 1 - pad) as f64;
    let r = radius as f64;
    let color = Rgba([40, 140, 230, 255]);
    for y in pad..size - pad {
        for x in pad..size - pad {
            let fx = x as f64;
            let fy = y as f64;
            let dx = if fx < x0 + r {
                x0 + r - fx
            } else if fx > x1 - r {
                fx - (x1 - r)
            } else {
                0.0
            };
            let dy = if fy < y0 + r {
                y0 + r - fy
            } else if fy > y1 - r {
                fy - (y1 - r)
            } else {
                0.0
            };
            if dx * dx + dy * dy <= r * r {
                img.put_pixel(x, y, color);
            }
        }
    }
    img.save_with_format(path, ImageFormat::Png)
        .map_err(|e| format!("save png {}: {e}", path.display()))
}

fn measure_solid_bbox(path: &Path) -> Result<(u32, u32), String> {
    let img = image::open(path)
        .map_err(|e| format!("open {}: {e}", path.display()))?
        .into_rgba8();
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (u32::MAX, u32::MAX, 0u32, 0u32);
    let mut any = false;
    for (x, y, px) in img.enumerate_pixels() {
        if px[3] > 180 {
            any = true;
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x + 1);
            max_y = max_y.max(y + 1);
        }
    }
    vassert!(any, "no solid pixels in {}", path.display());
    Ok((max_x - min_x, max_y - min_y))
}

fn assert_approx(actual: u32, expected: u32, delta: u32, msg: &str) -> Result<(), String> {
    vassert!(
        actual.abs_diff(expected) <= delta,
        "{msg}: expected {expected}±{delta}, got {actual}"
    );
    Ok(())
}

pub fn run() -> i32 {
    let binary = match find_binary("RINGO_NORMALIZE_APP_ICONS", "ringo-normalize-app-icons") {
        Some(p) => p,
        None => {
            eprintln!(
                "RINGO_NORMALIZE_APP_ICONS is not set and `ringo-normalize-app-icons` is not on PATH"
            );
            return 1;
        }
    };

    let mut suite = Suite::new("normalize_app_icons");

    suite.run("test_compliant_squircle_and_primary_apps_are_skipped", || -> TestResult {
        let fx = Fixture::new(&binary)?;
        write_desktop(&fx.apps, "compliant.desktop", "compliant-app")?;
        write_squircle_svg(&fx.icons.join("hicolor/scalable/apps/compliant-app.svg"), 16, 224, 50)?;

        write_desktop(&fx.apps, "tahoe.desktop", "tahoe-app")?;
        write_squircle_svg(&fx.icons.join("Ringo-Icons-Base-Dark/apps/scalable/tahoe-app.svg"), 24, 200, 40)?;
        write_squircle_svg(&fx.icons.join("hicolor/scalable/apps/tahoe-app.svg"), 0, 256, 48)?;

        write_desktop(&fx.apps, "device.desktop", "device-icon")?;
        write_squircle_svg(&fx.icons.join("Ringo-Icons-Base-Dark/devices/scalable/device-icon.svg"), 0, 256, 48)?;
        write_squircle_svg(&fx.icons.join("hicolor/scalable/apps/device-icon.svg"), 0, 256, 48)?;

        let stats = fx.run_bin()?;
        vassert!(!fx.out.join("apps/256/compliant-app.png").exists());
        vassert!(!fx.out.join("apps/256/tahoe-app.png").exists());
        vassert!(fx.out.join("apps/256/device-icon.png").exists());
        vassert_eq!(stats["normalized"].as_u64(), Some(1));
        Ok(TestOutcome::Pass)
    });

    suite.run("test_small_and_full_bleed_squircles_scale_to_224", || -> TestResult {
        let fx = Fixture::new(&binary)?;
        write_desktop(&fx.apps, "small.desktop", "small-app")?;
        write_squircle_png(&fx.icons.join("hicolor/256x256/apps/small-app.png"), 256, 25, 46)?;

        write_desktop(&fx.apps, "big.desktop", "big-app")?;
        write_squircle_png(&fx.icons.join("hicolor/256x256/apps/big-app.png"), 256, 0, 56)?;

        fx.run_bin()?;
        for name in ["small-app", "big-app"] {
            let out256 = fx.out.join("apps/256").join(format!("{name}.png"));
            let out128_2x = fx.out.join("apps@2x/128").join(format!("{name}.png"));
            vassert!(out256.is_file());
            vassert!(out128_2x.is_file());
            let (w, h) = measure_solid_bbox(&out256)?;
            assert_approx(w, 224, 2, &format!("{name} width"))?;
            assert_approx(h, 224, 2, &format!("{name} height"))?;
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("test_freeform_wide_and_white_logo_backplates", || -> TestResult {
        let fx = Fixture::new(&binary)?;
        write_desktop(&fx.apps, "wide.desktop", "wide-app")?;
        write_file_mkdir(
            &fx.icons.join("hicolor/scalable/apps/wide-app.svg"),
            b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"256\" height=\"256\" viewBox=\"0 0 256 256\"><rect x=\"16\" y=\"40\" width=\"224\" height=\"176\" rx=\"20\" fill=\"#2b5797\"/></svg>\n",
        )?;

        write_desktop(&fx.apps, "white.desktop", "white-logo")?;
        write_file_mkdir(
            &fx.icons.join("hicolor/scalable/apps/white-logo.svg"),
            b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"256\" height=\"256\" viewBox=\"0 0 256 256\"><circle cx=\"128\" cy=\"128\" r=\"96\" fill=\"none\" stroke=\"#ffffff\" stroke-width=\"24\"/></svg>\n",
        )?;

        fx.run_bin()?;
        let (w1, h1) = measure_solid_bbox(&fx.out.join("apps/256/wide-app.png"))?;
        assert_approx(w1, 224, 2, "wide-app width")?;
        assert_approx(h1, 224, 2, "wide-app height")?;
        let im_wide = image::open(fx.out.join("apps/256/wide-app.png"))
            .map_err(|e| format!("open wide-app.png: {e}"))?
            .into_rgba8();
        vassert!(im_wide.get_pixel(40, 40)[0] > 220, "wide-app tile should be light");

        let (w2, h2) = measure_solid_bbox(&fx.out.join("apps/256/white-logo.png"))?;
        assert_approx(w2, 224, 2, "white-logo width")?;
        assert_approx(h2, 224, 2, "white-logo height")?;
        let im_white = image::open(fx.out.join("apps/256/white-logo.png"))
            .map_err(|e| format!("open white-logo.png: {e}"))?
            .into_rgba8();
        vassert!(im_white.get_pixel(128, 128)[0] < 70, "white-logo tile should be dark");
        Ok(TestOutcome::Pass)
    });

    suite.run("test_cache_reuse_and_orphan_cleanup", || -> TestResult {
        let fx = Fixture::new(&binary)?;
        let desktop = write_desktop(&fx.apps, "temp.desktop", "temp-app")?;
        write_squircle_png(&fx.icons.join("hicolor/256x256/apps/temp-app.png"), 256, 0, 56)?;

        let stats1 = fx.run_bin()?;
        vassert_eq!(stats1["processed"].as_u64(), Some(1));
        vassert_eq!(stats1["cached"].as_u64(), Some(0));
        let out_png = fx.out.join("apps/256/temp-app.png");
        vassert!(out_png.is_file());
        let m1 = fs::metadata(&out_png).map_err(|e| format!("stat: {e}"))?;
        let mtime1 = (m1.mtime(), m1.mtime_nsec());

        let stats2 = fx.run_bin()?;
        vassert_eq!(stats2["processed"].as_u64(), Some(0));
        vassert_eq!(stats2["cached"].as_u64(), Some(1));
        let m2 = fs::metadata(&out_png).map_err(|e| format!("stat: {e}"))?;
        vassert_eq!((m2.mtime(), m2.mtime_nsec()), mtime1);

        fs::remove_file(&desktop).map_err(|e| format!("unlink desktop: {e}"))?;
        let stats3 = fx.run_bin()?;
        vassert!(stats3["removed"].as_u64().unwrap_or(0) >= 1);
        vassert!(!out_png.exists());
        Ok(TestOutcome::Pass)
    });

    suite.run("test_pixel_art_generation_from_iphone_icons", || -> TestResult {
        let fx = Fixture::new(&binary)?;
        let red_out = fx._td.path().join("out/Ringo-Icons-PixelArt-e62d42");
        let red_state = fx._td.path().join("state/pixel-art-e62d42.json");
        let green_out = fx._td.path().join("out/Ringo-Icons-PixelArt-3a944a");
        let green_state = fx._td.path().join("state/pixel-art-3a944a.json");

        write_desktop(&fx.apps, "primary.desktop", "primary-app")?;
        write_file_mkdir(
            &fx.icons.join("Ringo-Icons-Base-Dark/apps/scalable/primary-app.svg"),
            b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"256\" height=\"256\" viewBox=\"0 0 256 256\"><rect x=\"16\" y=\"16\" width=\"224\" height=\"224\" rx=\"48\" fill=\"#34c759\"/></svg>\n",
        )?;
        write_file_mkdir(
            &fx.icons.join("hicolor/scalable/apps/primary-app.svg"),
            b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"256\" height=\"256\" viewBox=\"0 0 256 256\"><rect x=\"0\" y=\"0\" width=\"256\" height=\"256\" rx=\"10\" fill=\"#ff3b30\"/></svg>\n",
        )?;

        write_desktop(&fx.apps, "wide.desktop", "wide-app")?;
        write_file_mkdir(
            &fx.icons.join("hicolor/scalable/apps/wide-app.svg"),
            b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"256\" height=\"256\" viewBox=\"0 0 256 256\"><rect x=\"16\" y=\"40\" width=\"224\" height=\"176\" rx=\"20\" fill=\"#2b5797\"/></svg>\n",
        )?;

        let run_px = |accent: &str, out_dir: &Path, st_file: &Path| -> Result<serde_json::Value, String> {
            let out = Command::new(&fx.binary)
                .args([
                    "--style",
                    "pixel-art",
                    "--accent-color",
                    accent,
                    "--desktop-dirs",
                    &fx.apps.to_string_lossy(),
                    "--icon-dirs",
                    &fx.icons.to_string_lossy(),
                    "--pixmap-dirs",
                    &fx.pixmaps.to_string_lossy(),
                    "--output",
                    &out_dir.to_string_lossy(),
                    "--state-file",
                    &st_file.to_string_lossy(),
                    "--json-stats",
                ])
                .output()
                .map_err(|e| format!("spawn {}: {e}", fx.binary.display()))?;
            vassert!(
                out.status.success(),
                "pixel-art normalize failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            serde_json::from_slice(&out.stdout).map_err(|e| format!("parse json stats: {e}"))
        };

        let s1 = run_px("#e62d42", &red_out, &red_state)?;
        vassert_eq!(s1["processed"].as_u64(), Some(2));
        vassert_eq!(s1["normalized"].as_u64(), Some(2));

        let idx = fs::read_to_string(red_out.join("index.theme"))
            .map_err(|e| format!("read pixel index.theme: {e}"))?;
        vassert!(!idx.contains("Inherits="), "pixel index.theme must not contain Inherits=");
        vassert!(
            idx.contains("Directories=apps/256,places/256\n"),
            "pixel index.theme must list apps/256,places/256"
        );

        let assert_pixel_grid_png = |path: &Path| -> Result<Vec<u8>, String> {
            vassert!(path.is_file(), "missing pixel-art png: {}", path.display());
            let img = image::open(path)
                .map_err(|e| format!("open {}: {e}", path.display()))?
                .into_rgba8();
            vassert_eq!(img.dimensions(), (256, 256));
            vassert_eq!(img.get_pixel(0, 0)[3], 0);
            vassert_eq!(img.get_pixel(255, 255)[3], 0);
            for by in 0..20u32 {
                for bx in 0..20u32 {
                    let ox = 18 + bx * 11;
                    let oy = 18 + by * 11;
                    let first = img.get_pixel(ox, oy).0;
                    vassert!(
                        first[3] == 0 || first[3] == 255,
                        "expected binary alpha in pixel-art output"
                    );
                    for dy in 0..11u32 {
                        for dx in 0..11u32 {
                            vassert_eq!(img.get_pixel(ox + dx, oy + dy).0, first);
                        }
                    }
                }
            }
            fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))
        };

        let red_p256 = red_out.join("apps/256/primary-app.png");
        assert_pixel_grid_png(&red_p256)?;
        vassert!(red_out.join("apps/256/wide-app.png").is_file());
        let red_img = image::open(&red_p256)
            .map_err(|e| format!("open {}: {e}", red_p256.display()))?
            .into_rgba8();
        let red_center = red_img.get_pixel(128, 128).0;
        vassert!(red_center[0] > red_center[1] && red_center[0] > red_center[2], "expected red-accented pixel");

        let red_trash = assert_pixel_grid_png(&red_out.join("places/256/user-trash.png"))?;
        let red_trash_full = assert_pixel_grid_png(&red_out.join("places/256/user-trash-full.png"))?;
        vassert!(red_trash != red_trash_full, "empty and full trash icons must differ");

        let s2 = run_px("#e62d42", &red_out, &red_state)?;
        vassert_eq!(s2["processed"].as_u64(), Some(0));
        vassert_eq!(s2["cached"].as_u64(), Some(2));

        run_px("#3a944a", &green_out, &green_state)?;
        let green_img = image::open(green_out.join("apps/256/primary-app.png"))
            .map_err(|e| format!("open green primary-app.png: {e}"))?
            .into_rgba8();
        let green_center = green_img.get_pixel(128, 128).0;
        vassert!(
            green_center[1] > green_center[0] && green_center[1] > green_center[2],
            "expected green-accented pixel"
        );
        vassert!(red_center != green_center, "red and green accent pixels must differ");
        let green_trash = assert_pixel_grid_png(&green_out.join("places/256/user-trash.png"))?;
        let green_trash_full =
            assert_pixel_grid_png(&green_out.join("places/256/user-trash-full.png"))?;
        vassert!(red_trash != green_trash, "red and green user-trash icons must differ");
        vassert!(
            red_trash_full != green_trash_full,
            "red and green user-trash-full icons must differ"
        );
        Ok(TestOutcome::Pass)
    });

    suite.finish()
}
