use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LauncherEntryState {
    pub app_id: String,
    pub count: i64,
    pub count_visible: bool,
    pub progress: f64,
    pub progress_visible: bool,
    pub urgent: bool,
    pub quicklist_path: Option<String>,
    pub bus_name: Option<String>,
}

impl LauncherEntryState {
    pub fn new(app_id: String) -> Self {
        Self {
            app_id,
            count: 0,
            count_visible: false,
            progress: 0.0,
            progress_visible: false,
            urgent: false,
            quicklist_path: None,
            bus_name: None,
        }
    }

    pub fn effective_count(&self) -> Option<i64> {
        (self.count_visible && self.count > 0).then_some(self.count)
    }

    pub fn effective_progress(&self) -> Option<f64> {
        self.progress_visible.then(|| self.progress.clamp(0.0, 1.0))
    }
}

/// Normalize UnityLauncher desktop URIs (`application://foo.desktop` / file paths) to desktop IDs.
pub fn normalize_app_uri(app_uri: &str) -> String {
    let trimmed = app_uri.trim();
    let stripped = trimmed
        .strip_prefix("application://")
        .or_else(|| trimmed.strip_prefix("file://"))
        .unwrap_or(trimmed);
    let base = stripped.rsplit('/').next().unwrap_or(stripped);
    if base.ends_with(".desktop") {
        base.to_string()
    } else if base.is_empty() {
        String::new()
    } else {
        format!("{base}.desktop")
    }
}

/// Tracks active `com.canonical.Unity.LauncherEntry` registrations per app ID and D-Bus sender.
#[derive(Debug, Default)]
pub struct LauncherRegistry {
    entries: HashMap<String, LauncherEntryState>,
    by_sender: HashMap<String, Vec<String>>,
}

impl LauncherRegistry {
    pub fn update_entry(
        &mut self,
        sender: &str,
        app_uri: &str,
        count: Option<i64>,
        count_visible: Option<bool>,
        progress: Option<f64>,
        progress_visible: Option<bool>,
        urgent: Option<bool>,
        quicklist: Option<Option<String>>,
    ) -> Option<&LauncherEntryState> {
        let app_id = normalize_app_uri(app_uri);
        if app_id.is_empty() {
            return None;
        }
        let sender_apps = self.by_sender.entry(sender.to_string()).or_default();
        if !sender_apps.contains(&app_id) {
            sender_apps.push(app_id.clone());
        }

        let entry = self
            .entries
            .entry(app_id.clone())
            .or_insert_with(|| LauncherEntryState::new(app_id.clone()));
        entry.bus_name = Some(sender.to_string());
        if let Some(c) = count {
            entry.count = c;
        }
        if let Some(v) = count_visible {
            entry.count_visible = v;
        }
        if let Some(p) = progress {
            entry.progress = p.clamp(0.0, 1.0);
        }
        if let Some(v) = progress_visible {
            entry.progress_visible = v;
        }
        if let Some(u) = urgent {
            entry.urgent = u;
        }
        if let Some(q) = quicklist {
            entry.quicklist_path = q.filter(|s| !s.is_empty());
        }
        self.entries.get(&app_id)
    }

    pub fn remove_sender(&mut self, sender: &str) -> Vec<String> {
        let Some(apps) = self.by_sender.remove(sender) else {
            return Vec::new();
        };
        let mut cleared = Vec::new();
        for app_id in apps {
            if let Some(e) = self.entries.get(&app_id) {
                if e.bus_name.as_deref() == Some(sender) {
                    self.entries.remove(&app_id);
                    cleared.push(app_id);
                }
            }
        }
        cleared
    }

    pub fn get(&self, app_id: &str) -> Option<&LauncherEntryState> {
        self.entries.get(app_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbusMenuNode {
    pub id: i32,
    pub label: String,
    pub is_separator: bool,
    pub visible: bool,
    pub enabled: bool,
    pub toggle_type: Option<String>,
    pub toggle_state: i32,
    pub icon_name: Option<String>,
    pub children: Vec<DbusMenuNode>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launcher_registry_normalizes_uri_and_cleans_up_sender() {
        let mut reg = LauncherRegistry::default();
        reg.update_entry(
            ":1.42",
            "application://org.gnome.Nautilus.desktop",
            Some(3),
            Some(true),
            Some(0.75),
            Some(true),
            Some(false),
            Some(Some("/com/canonical/menu".into())),
        );
        let entry = reg.get("org.gnome.Nautilus.desktop").unwrap();
        assert_eq!(entry.effective_count(), Some(3));
        assert_eq!(entry.effective_progress(), Some(0.75));
        assert_eq!(entry.quicklist_path.as_deref(), Some("/com/canonical/menu"));

        let removed = reg.remove_sender(":1.42");
        assert_eq!(removed, vec!["org.gnome.Nautilus.desktop"]);
        assert!(reg.get("org.gnome.Nautilus.desktop").is_none());
    }
}
