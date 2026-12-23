pub const VM_WINDOW_CLASSES: &[&str] = &["looking-glass-client", "googlebook-os"];
pub const STEAM_WINDOW_PREFIX: &str = "steam_app_";
pub const STEAM_WINDOW_CLASSES: &[&str] = &["steam_proton", "gamescope"];
pub const STEAM_CLIENT_CLASSES: &[&str] = &["steam", "steamwebhelper"];

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VmWindowCandidate {
    pub wm_class: String,
    pub wm_class_instance: String,
    pub is_steam_game_process: bool,
    pub fullscreen: bool,
    pub minimized: bool,
    pub on_active_workspace: bool,
    pub monitor: i32,
}

pub fn is_steam_game_window_class(wm_class: Option<&str>) -> bool {
    let Some(cls) = wm_class else {
        return false;
    };
    let lower = cls.to_ascii_lowercase();
    lower.starts_with(STEAM_WINDOW_PREFIX) || STEAM_WINDOW_CLASSES.iter().any(|&v| v == lower)
}

pub fn is_steam_client_window_class(wm_class: Option<&str>) -> bool {
    let Some(cls) = wm_class else {
        return false;
    };
    let lower = cls.to_ascii_lowercase();
    STEAM_CLIENT_CLASSES.iter().any(|&v| v == lower)
}

pub fn is_vm_window_class(wm_class: Option<&str>) -> bool {
    let Some(cls) = wm_class else {
        return false;
    };
    let lower = cls.to_ascii_lowercase();
    VM_WINDOW_CLASSES.iter().any(|&v| v == lower) || is_steam_game_window_class(Some(&lower))
}

pub fn has_steam_game_env(environ_bytes: &[u8]) -> bool {
    environ_bytes.split(|&b| b == 0).any(|entry| {
        entry
            .strip_prefix(b"SteamAppId=")
            .or_else(|| entry.strip_prefix(b"SteamGameId="))
            .is_some_and(|val| !val.is_empty())
    })
}

pub fn is_candidate_dock_suppressed(candidate: &VmWindowCandidate) -> bool {
    if is_vm_window_class(Some(&candidate.wm_class))
        || is_vm_window_class(Some(&candidate.wm_class_instance))
    {
        return true;
    }
    candidate.is_steam_game_process
        && !is_steam_client_window_class(Some(&candidate.wm_class))
        && !is_steam_client_window_class(Some(&candidate.wm_class_instance))
}

pub fn vm_window_monitor(candidate: &VmWindowCandidate) -> Option<i32> {
    if !is_candidate_dock_suppressed(candidate)
        || candidate.minimized
        || !candidate.on_active_workspace
        || candidate.monitor < 0
    {
        return None;
    }
    Some(candidate.monitor)
}

pub fn compute_vm_blocked_monitors(candidates: &[VmWindowCandidate]) -> Vec<i32> {
    let mut monitors: Vec<i32> = candidates.iter().filter_map(vm_window_monitor).collect();
    monitors.sort_unstable();
    monitors.dedup();
    monitors
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vm_and_steam_classes_match_expected_windows() {
        assert!(is_vm_window_class(Some("Looking-Glass-Client")));
        assert!(is_vm_window_class(Some("googlebook-os")));
        assert!(is_vm_window_class(Some("steam_app_39210")));
        assert!(is_vm_window_class(Some("steam_app_0")));
        assert!(is_vm_window_class(Some("STEAM_PROTON")));
        assert!(is_vm_window_class(Some("gamescope")));
        assert!(!is_vm_window_class(Some("firefox")));
        assert!(!is_vm_window_class(Some("steam")));
        assert!(!is_vm_window_class(Some("steamwebhelper")));
        assert!(is_steam_client_window_class(Some("Steam")));
        assert!(is_steam_client_window_class(Some("steamwebhelper")));
    }

    #[test]
    fn steam_game_env_detects_non_empty_steam_app_or_game_id() {
        assert!(has_steam_game_env(b"FOO=1\0SteamAppId=39210\0BAR=2\0"));
        assert!(has_steam_game_env(
            b"SteamGameId=12956941284295049216\0PATH=/usr/bin\0"
        ));
        assert!(!has_steam_game_env(b"SteamAppId=\0SteamGameId=\0FOO=bar\0"));
        assert!(!has_steam_game_env(b"PATH=/usr/bin\0"));
    }

    #[test]
    fn blocks_vm_and_steam_windows_regardless_of_fullscreen() {
        let vm_fs = VmWindowCandidate {
            wm_class: "looking-glass-client".into(),
            fullscreen: true,
            on_active_workspace: true,
            monitor: 1,
            ..Default::default()
        };
        let vm_windowed = VmWindowCandidate {
            wm_class: "googlebook-os".into(),
            fullscreen: false,
            on_active_workspace: true,
            monitor: 0,
            ..Default::default()
        };
        let steam_proton = VmWindowCandidate {
            wm_class: "steam_app_39210".into(),
            fullscreen: false,
            on_active_workspace: true,
            monitor: 2,
            ..Default::default()
        };
        let steam_instance = VmWindowCandidate {
            wm_class: "SomeGame.exe".into(),
            wm_class_instance: "steam_app_0".into(),
            fullscreen: false,
            on_active_workspace: true,
            monitor: 3,
            ..Default::default()
        };
        let native_steam_game = VmWindowCandidate {
            wm_class: "native-game".into(),
            is_steam_game_process: true,
            fullscreen: false,
            on_active_workspace: true,
            monitor: 4,
            ..Default::default()
        };
        let steam_client_with_env = VmWindowCandidate {
            wm_class: "steamwebhelper".into(),
            is_steam_game_process: true,
            fullscreen: false,
            on_active_workspace: true,
            monitor: 5,
            ..Default::default()
        };
        let minimized_vm = VmWindowCandidate {
            wm_class: "looking-glass-client".into(),
            fullscreen: true,
            minimized: true,
            on_active_workspace: true,
            monitor: 6,
            ..Default::default()
        };
        let inactive_ws = VmWindowCandidate {
            wm_class: "steam_app_39210".into(),
            fullscreen: true,
            minimized: false,
            on_active_workspace: false,
            monitor: 7,
            ..Default::default()
        };
        let negative_mon = VmWindowCandidate {
            wm_class: "gamescope".into(),
            fullscreen: true,
            minimized: false,
            on_active_workspace: true,
            monitor: -1,
            ..Default::default()
        };
        assert_eq!(
            compute_vm_blocked_monitors(&[
                vm_fs,
                vm_windowed,
                steam_proton,
                steam_instance,
                native_steam_game,
                steam_client_with_env,
                minimized_vm,
                inactive_ws,
                negative_mon,
            ]),
            vec![0, 1, 2, 3, 4]
        );
    }
}
