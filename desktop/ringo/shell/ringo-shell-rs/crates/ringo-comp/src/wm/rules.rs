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
}
