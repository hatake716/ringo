//! Window rules ported from Ringo extensions:
//! - `ringo-spotlight-position` (`org.nixos.Spotlight` centered at 14% workarea height)
//! - `ringo-desktop-icons` (`org.ringo.DesktopIcons` sticky background rule)
//! - `dock-core::vm_screen` (Steam game / Looking Glass / GooglebookOS dock suppression)

use ringo_ipc::RectI32;

pub const SPOTLIGHT_APP_ID: &str = "org.nixos.Spotlight";
pub const SPOTLIGHT_TOP_RATIO: f64 = 0.14;
pub const DESKTOP_ICONS_APP_ID: &str = "org.ringo.DesktopIcons";
pub const SHELL_UI_APP_ID: &str = "org.ringo.ShellUI";
pub const SHELL_UI_SMOKE_APP_ID: &str = "org.ringo.ShellUISmoke";

pub const VM_WINDOW_CLASSES: &[&str] = &["looking-glass-client", "googlebook-os"];
pub const STEAM_GAME_PREFIX: &str = "steam_app_";
pub const STEAM_GAME_CLASSES: &[&str] = &["steam_proton", "gamescope"];
pub const YOUTUBE_GEMINI_HELPER_APP_ID: &str = "chrome-khlcddhgakjekeiknonhjibaipkikdjg-Default";
pub const YOUTUBE_GEMINI_HELPER_X11_INSTANCE: &str = "crx_khlcddhgakjekeiknonhjibaipkikdjg";
pub const YOUTUBE_DESKTOP_CLASS_ARG: &str = "--class=org.nixos.YouTubeDesktop";
pub const YOUTUBE_DESKTOP_PROFILE_SUFFIX: &str = "/nixos-youtube-desktop/profile";

pub fn is_spotlight_window(app_id: &str) -> bool {
    app_id.eq_ignore_ascii_case(SPOTLIGHT_APP_ID)
}

pub fn is_desktop_icons_window(app_id: &str) -> bool {
    app_id.eq_ignore_ascii_case(DESKTOP_ICONS_APP_ID)
        || app_id.eq_ignore_ascii_case("ding-daemon")
}

pub fn is_shell_ui_window(app_id: &str) -> bool {
    app_id.eq_ignore_ascii_case(SHELL_UI_APP_ID)
        || app_id.eq_ignore_ascii_case(SHELL_UI_SMOKE_APP_ID)
}

pub fn is_steam_game_class(cls: &str) -> bool {
    let lower = cls.to_ascii_lowercase();
    lower.starts_with(STEAM_GAME_PREFIX) || STEAM_GAME_CLASSES.iter().any(|&c| c == lower)
}

pub fn is_vm_window_class(cls: &str) -> bool {
    let lower = cls.to_ascii_lowercase();
    VM_WINDOW_CLASSES.iter().any(|&c| c == lower)
}

pub fn is_youtube_gemini_helper_class(app_id: &str, wm_class_instance: &str) -> bool {
    app_id.eq_ignore_ascii_case(YOUTUBE_GEMINI_HELPER_APP_ID)
        || wm_class_instance.eq_ignore_ascii_case(YOUTUBE_GEMINI_HELPER_APP_ID)
        || wm_class_instance.eq_ignore_ascii_case(YOUTUBE_GEMINI_HELPER_X11_INSTANCE)
}

fn is_valid_youtube_profile_path(path_str: &str) -> bool {
    let trimmed = path_str.trim_end_matches('/');
    trimmed.starts_with('/')
        && trimmed.ends_with(YOUTUBE_DESKTOP_PROFILE_SUFFIX)
        && !std::path::Path::new(trimmed)
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
}

pub fn cmdline_matches_youtube_desktop(cmdline_bytes: &[u8]) -> bool {
    let mut has_class = false;
    let mut has_profile = false;
    for segment in cmdline_bytes.split(|&b| b == 0) {
        if segment.is_empty() {
            continue;
        }
        if segment == YOUTUBE_DESKTOP_CLASS_ARG.as_bytes() {
            has_class = true;
        } else if let Some(rest) = segment.strip_prefix(b"--user-data-dir=") {
            if std::str::from_utf8(rest).is_ok_and(is_valid_youtube_profile_path) {
                has_profile = true;
            }
        } else if segment.contains(&b' ') {
            for token in segment.split(|&b| b == b' ') {
                if token == YOUTUBE_DESKTOP_CLASS_ARG.as_bytes() {
                    has_class = true;
                } else if let Some(rest) = token.strip_prefix(b"--user-data-dir=") {
                    if std::str::from_utf8(rest).is_ok_and(is_valid_youtube_profile_path) {
                        has_profile = true;
                    }
                }
            }
            if !has_profile {
                if let Ok(seg_str) = std::str::from_utf8(segment) {
                    for (pos, _) in seg_str.match_indices("--user-data-dir=") {
                        if pos > 0 && seg_str.as_bytes()[pos - 1] != b' ' {
                            continue;
                        }
                        let after = &seg_str[pos + "--user-data-dir=".len()..];
                        let end = after.find(" --").unwrap_or(after.len());
                        if is_valid_youtube_profile_path(after[..end].trim_end()) {
                            has_profile = true;
                            break;
                        }
                    }
                }
            }
        }
        if has_class && has_profile {
            return true;
        }
    }
    false
}

/// Checks `/proc/<pid>/cmdline` to verify the process is the YouTube Desktop Chromium profile.
pub fn is_youtube_desktop_pid(pid: u32) -> bool {
    let Ok(bytes) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
        return false;
    };
    cmdline_matches_youtube_desktop(&bytes)
}

/// Checks `/proc/<pid>/environ` for non-empty `SteamAppId=` or `SteamGameId=`.
pub fn is_steam_game_pid(pid: u32) -> bool {
    let Ok(bytes) = std::fs::read(format!("/proc/{pid}/environ")) else {
        return false;
    };
    bytes.split(|&b| b == 0).any(|entry| {
        entry
            .strip_prefix(b"SteamAppId=")
            .or_else(|| entry.strip_prefix(b"SteamGameId="))
            .is_some_and(|v| !v.is_empty())
    })
}

/// Computes the exact screen position for Nix-Spotlight: horizontally centered inside `workarea`
/// at `workarea.y + round(workarea.height * 0.14)`, clamped inside the workarea.
pub fn apply_spotlight_rule(workarea: RectI32, win_width: i32, win_height: i32) -> (i32, i32) {
    let x = workarea.x + ((workarea.width - win_width) / 2);
    let max_y = (workarea.y + workarea.height - win_height).max(workarea.y);
    let raw_y = workarea.y + (workarea.height as f64 * SPOTLIGHT_TOP_RATIO).round() as i32;
    let y = raw_y.clamp(workarea.y, max_y);
    (x.max(workarea.x), y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spotlight_centered_at_14_percent_of_workarea() {
        let wa = RectI32::new(1920, 28, 1920, 972);
        let (x, y) = apply_spotlight_rule(wa, 760, 112);
        assert_eq!(x, 1920 + (1920 - 760) / 2);
        assert_eq!(y, 28 + (972.0_f64 * 0.14).round() as i32);

        // Clamped when results expand tall.
        let (_, y_tall) = apply_spotlight_rule(wa, 760, 960);
        assert_eq!(y_tall, 28 + 972 - 960);
    }

    #[test]
    fn vm_and_steam_rules_match_dock_core() {
        assert!(is_steam_game_class("steam_app_1245620"));
        assert!(is_steam_game_class("gamescope"));
        assert!(!is_steam_game_class("steam"));
        assert!(is_vm_window_class("Looking-Glass-Client"));
        assert!(is_vm_window_class("googlebook-os"));
        assert!(is_spotlight_window("org.nixos.Spotlight"));
        assert!(is_desktop_icons_window("org.ringo.DesktopIcons"));
        assert!(is_shell_ui_window("org.ringo.ShellUI"));
        assert!(is_shell_ui_window("org.ringo.ShellUISmoke"));
        assert!(!is_shell_ui_window("org.ringo.Terminal"));
    }

    #[test]
    fn youtube_gemini_helper_class_and_cmdline_rules() {
        assert!(is_youtube_gemini_helper_class(
            "chrome-khlcddhgakjekeiknonhjibaipkikdjg-Default",
            "chrome-khlcddhgakjekeiknonhjibaipkikdjg-Default"
        ));
        assert!(is_youtube_gemini_helper_class(
            "CHROME-KHLCDDHGAkjekeiknonhjibaipkikdjg-default",
            ""
        ));
        assert!(is_youtube_gemini_helper_class(
            "Chromium-browser",
            "crx_khlcddhgakjekeiknonhjibaipkikdjg"
        ));
        assert!(!is_youtube_gemini_helper_class(
            "chrome-www.youtube.com__-Default",
            "chrome-www.youtube.com__-Default"
        ));
        assert!(!is_youtube_gemini_helper_class(
            "org.nixos.YouTubeDesktop",
            "org.nixos.YouTubeDesktop"
        ));
        assert!(!is_youtube_gemini_helper_class("chromium", "chromium"));
        assert!(!is_youtube_gemini_helper_class("", ""));

        let valid_cmdline = b"/nix/store/abc-chromium/bin/chromium\0\
            --user-data-dir=/home/takeshi/.local/share/nixos-youtube-desktop/profile\0\
            --app=https://www.youtube.com/?hl=ja&gl=JP\0\
            --class=org.nixos.YouTubeDesktop\0\
            --name=org.nixos.YouTubeDesktop\0";
        assert!(cmdline_matches_youtube_desktop(valid_cmdline));

        let missing_class = b"/nix/store/abc-chromium/bin/chromium\0\
            --user-data-dir=/home/takeshi/.local/share/nixos-youtube-desktop/profile\0";
        assert!(!cmdline_matches_youtube_desktop(missing_class));

        let wrong_profile = b"/nix/store/abc-chromium/bin/chromium\0\
            --user-data-dir=/home/takeshi/.config/chromium\0\
            --class=org.nixos.YouTubeDesktop\0";
        assert!(!cmdline_matches_youtube_desktop(wrong_profile));

        let relative_profile = b"/nix/store/abc-chromium/bin/chromium\0\
            --user-data-dir=nixos-youtube-desktop/profile\0\
            --class=org.nixos.YouTubeDesktop\0";
        assert!(!cmdline_matches_youtube_desktop(relative_profile));

        let traversal_profile = b"/nix/store/abc-chromium/bin/chromium\0\
            --user-data-dir=/tmp/evil/../nixos-youtube-desktop/profile\0\
            --class=org.nixos.YouTubeDesktop\0";
        assert!(!cmdline_matches_youtube_desktop(traversal_profile));

        // Chromium SetProcessTitleFromCommandLine() replaces internal NULs with ASCII spaces.
        let space_joined_valid = b"/nix/store/abc-chromium/bin/chromium \
            --ozone-platform-hint=auto \
            --user-data-dir=/home/takeshi/.local/share/nixos-youtube-desktop/profile \
            --app=https://www.youtube.com/?hl=ja&gl=JP \
            --class=org.nixos.YouTubeDesktop \
            --name=org.nixos.YouTubeDesktop\0";
        assert!(cmdline_matches_youtube_desktop(space_joined_valid));

        let space_joined_with_home_space = b"/nix/store/abc-chromium/bin/chromium \
            --user-data-dir=/home/my user/.local/share/nixos-youtube-desktop/profile \
            --app=https://www.youtube.com/?hl=ja&gl=JP \
            --class=org.nixos.YouTubeDesktop\0";
        assert!(cmdline_matches_youtube_desktop(space_joined_with_home_space));

        let space_joined_fake_class = b"/nix/store/abc-chromium/bin/chromium \
            --user-data-dir=/home/takeshi/.local/share/nixos-youtube-desktop/profile \
            --class=org.nixos.YouTubeDesktopFake\0";
        assert!(!cmdline_matches_youtube_desktop(space_joined_fake_class));

        let space_joined_wrong_profile = b"/nix/store/abc-chromium/bin/chromium \
            --user-data-dir=/home/takeshi/.config/chromium \
            --class=org.nixos.YouTubeDesktop\0";
        assert!(!cmdline_matches_youtube_desktop(space_joined_wrong_profile));

        let space_joined_relative = b"/nix/store/abc-chromium/bin/chromium \
            --user-data-dir=nixos-youtube-desktop/profile \
            --class=org.nixos.YouTubeDesktop\0";
        assert!(!cmdline_matches_youtube_desktop(space_joined_relative));

        let space_joined_traversal = b"/nix/store/abc-chromium/bin/chromium \
            --user-data-dir=/tmp/evil/../nixos-youtube-desktop/profile \
            --class=org.nixos.YouTubeDesktop\0";
        assert!(!cmdline_matches_youtube_desktop(space_joined_traversal));

        let space_joined_missing_class = b"/nix/store/abc-chromium/bin/chromium \
            --user-data-dir=/home/takeshi/.local/share/nixos-youtube-desktop/profile\0";
        assert!(!cmdline_matches_youtube_desktop(space_joined_missing_class));

        assert!(!cmdline_matches_youtube_desktop(b""));
    }
}
