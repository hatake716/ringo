//! システムの世代 (/run/current-system) が切り替わったことに気づく。
//!
//! Python 版 apps/spotlight/generation.py の Rust 移植。
//! Spotlight は常駐するため、NixOS の switch で /run/current-system の
//! シンボリックリンクが張り替わったことを検知し、窓が隠れているときに
//! プロセスを終了して次の起動で新しい一覧を読み直す。

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gio::prelude::*;

pub const PROFILE_ENV: &str = "NIX_SPOTLIGHT_SYSTEM_PROFILE";
pub const DEFAULT_PROFILE: &str = "/run/current-system";

fn resolve(path: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(path).ok()
}

pub struct SystemGeneration {
    profile: PathBuf,
    initial: Option<PathBuf>,
    _monitor: Option<gio::FileMonitor>,
}

impl SystemGeneration {
    pub fn new<F>(on_changed: F, profile: Option<PathBuf>) -> Self
    where
        F: Fn() + 'static,
    {
        let profile = profile.unwrap_or_else(|| {
            std::env::var(PROFILE_ENV)
                .ok()
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(DEFAULT_PROFILE))
        });
        let initial = resolve(&profile);
        let Some(ref initial_path) = initial else {
            return SystemGeneration {
                profile,
                initial: None,
                _monitor: None,
            };
        };

        let parent = profile.parent().unwrap_or_else(|| Path::new("/"));
        let monitor = gio::File::for_path(parent)
            .monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE)
            .ok();

        if let Some(ref mon) = monitor {
            let name = profile
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let profile_clone = profile.clone();
            let initial_clone = initial_path.clone();
            let notified = Rc::new(Cell::new(false));
            mon.connect_changed(move |_mon, file, other_file, _event| {
                if notified.get() {
                    return;
                }
                let matches = [Some(file), other_file].into_iter().flatten().any(|f| {
                    f.basename()
                        .map(|b| b.to_string_lossy() == name.as_str())
                        .unwrap_or(false)
                });
                if !matches {
                    return;
                }
                if resolve(&profile_clone).is_some_and(|cur| cur != initial_clone) {
                    notified.set(true);
                    on_changed();
                }
            });
        }

        SystemGeneration {
            profile,
            initial,
            _monitor: monitor,
        }
    }

    pub fn changed(&self) -> bool {
        let Some(ref initial) = self.initial else {
            return false;
        };
        resolve(&self.profile).is_some_and(|cur| cur != *initial)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn detects_symlink_generation_change() {
        let dir = std::env::temp_dir().join(format!(
            "spotlight-gen-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let gen1 = dir.join("gen1");
        let gen2 = dir.join("gen2");
        std::fs::create_dir(&gen1).unwrap();
        std::fs::create_dir(&gen2).unwrap();
        let link = dir.join("current-system");
        symlink(&gen1, &link).unwrap();

        let watcher = SystemGeneration::new(|| {}, Some(link.clone()));
        assert!(!watcher.changed());

        let tmp = dir.join("current-system.tmp");
        symlink(&gen2, &tmp).unwrap();
        std::fs::rename(&tmp, &link).unwrap();

        assert!(watcher.changed());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
