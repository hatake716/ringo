//! Google Drive mount capacity tracker matching `cloud_storage.py`.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use chrono::Local;
use serde_json::Value;

use crate::proc_util::{run_command_timeout, CmdError};

pub const MOUNT: &str = "/mnt/googledrive";
pub const REMOTE: &str = "googledrive:";
pub const MOUNTINFO: &str = "/proc/self/mountinfo";

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DriveValues {
    pub used: Option<u64>,
    pub total: Option<u64>,
    pub free: Option<u64>,
    pub drive_used: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveSample {
    pub used: Option<u64>,
    pub total: Option<u64>,
    pub free: Option<u64>,
    pub drive_used: Option<u64>,
    pub name: String,
    pub mount: String,
    pub stale: bool,
    pub status: String,
}

pub fn mount_id_from_text(text: &str) -> Option<String> {
    for line in text.lines() {
        let Some((left, right)) = line.split_once(" - ") else {
            continue;
        };
        let before: Vec<&str> = left.split_whitespace().collect();
        let after: Vec<&str> = right.split_whitespace().collect();
        if before.len() >= 5
            && before[4] == MOUNT
            && after.len() >= 2
            && after[0] == "fuse.rclone"
            && after[1] == REMOTE
        {
            return Some(before[0].to_string());
        }
    }
    None
}

pub fn mount_id() -> Option<String> {
    let text = fs::read_to_string(MOUNTINFO).ok()?;
    mount_id_from_text(&text)
}

fn nonneg_u64(v: Option<&Value>) -> Option<u64> {
    let val = v?;
    if val.is_boolean() || val.is_f64() {
        // rclone `about --json` returns integer byte counts; check integer representation.
        return val.as_u64();
    }
    val.as_u64()
}

pub fn parse_about_output(stdout: &[u8]) -> Result<DriveValues, String> {
    let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(stdout) else {
        return Err("Google Drive の容量応答を読み取れません".to_string());
    };
    let total = nonneg_u64(map.get("total"));
    let free = nonneg_u64(map.get("free"));
    let drive_used = nonneg_u64(map.get("used"));
    let other = nonneg_u64(map.get("other"));

    let mut used = None;
    if let (Some(du), Some(ot)) = (drive_used, other) {
        used = du.checked_add(ot);
    } else if let (Some(t), Some(f)) = (total, free) {
        if t >= f {
            used = Some(t - f);
        }
    }
    Ok(DriveValues {
        used,
        total,
        free,
        drive_used,
    })
}

pub fn query_about() -> Result<DriveValues, String> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| glib::home_dir());
    let conf = home.join(".config/rclone/rclone.conf");
    let conf_s = conf.to_string_lossy().into_owned();
    let res = run_command_timeout(
        "rclone",
        &[
            "--config",
            &conf_s,
            "about",
            REMOTE,
            "--json",
            "--retries",
            "1",
            "--low-level-retries",
            "1",
            "--contimeout",
            "3s",
            "--timeout",
            "5s",
        ],
        None,
        None,
        Duration::from_secs(8),
        1024 * 1024,
    );
    let out = match res {
        Ok(o) => o,
        Err(CmdError::Timeout) => return Err("Google Drive への照会がタイムアウトしました".into()),
        Err(_) => return Err("rclone を起動できません".into()),
    };
    if out.status != 0 {
        let err_str = String::from_utf8_lossy(&out.stderr);
        if err_str.contains("rateLimitExceeded") || err_str.contains("RATE_LIMIT_EXCEEDED") {
            return Err("Google API の照会回数制限".into());
        }
        return Err("Google Drive の容量を取得できません".into());
    }
    parse_about_output(&out.stdout)
}

pub fn parse_stat_output(stdout: &[u8]) -> Option<DriveValues> {
    let text = String::from_utf8_lossy(stdout);
    let mut parts = text.split_whitespace();
    let block: u128 = parts.next()?.parse().ok()?;
    let blocks: u128 = parts.next()?.parse().ok()?;
    let available: u128 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || block == 0 {
        return None;
    }
    let total = block.checked_mul(blocks)?;
    let free = block.checked_mul(available)?;
    let one_pib: u128 = 1u128 << 50;
    if total == 0 || total >= one_pib || free > total {
        return None;
    }
    Some(DriveValues {
        total: u64::try_from(total).ok(),
        free: u64::try_from(free).ok(),
        used: u64::try_from(total - free).ok(),
        drive_used: None,
    })
}

pub fn mount_usage() -> Option<DriveValues> {
    let out = run_command_timeout(
        "stat",
        &["--file-system", "--format=%S %b %a", "--", MOUNT],
        None,
        None,
        Duration::from_secs(2),
        4096,
    )
    .ok()?;
    if out.status != 0 {
        return None;
    }
    parse_stat_output(&out.stdout)
}

pub struct GoogleDriveStorage {
    mount_id: Option<String>,
    next_poll: Option<Instant>,
    api_reading: Option<(DriveValues, String)>,
    last: Option<DriveSample>,
}

impl Default for GoogleDriveStorage {
    fn default() -> Self {
        Self::new()
    }
}

impl GoogleDriveStorage {
    pub fn new() -> Self {
        Self {
            mount_id: None,
            next_poll: None,
            api_reading: None,
            last: None,
        }
    }

    pub fn sample(&mut self) -> Option<DriveSample> {
        self.sample_with(&mount_id, &query_about, &mount_usage)
    }

    pub fn sample_with(
        &mut self,
        get_mount: &dyn Fn() -> Option<String>,
        get_about: &dyn Fn() -> Result<DriveValues, String>,
        get_cache: &dyn Fn() -> Option<DriveValues>,
    ) -> Option<DriveSample> {
        let mid = get_mount();
        if mid != self.mount_id {
            self.mount_id = mid.clone();
            self.next_poll = None;
            self.api_reading = None;
            self.last = None;
        }
        let mid = mid?;
        if let Some(deadline) = self.next_poll {
            if Instant::now() < deadline {
                return self.last.clone();
            }
        }
        let stamp = Local::now().format("%m/%d %H:%M").to_string();
        let (values, status, stale) = match get_about() {
            Ok(vals) => {
                let mut st = if vals != DriveValues::default() {
                    "Google Drive API".to_string()
                } else {
                    "容量はアカウントから提供されていません".to_string()
                };
                self.api_reading = if vals != DriveValues::default() {
                    Some((vals.clone(), stamp.clone()))
                } else {
                    None
                };
                st.push_str(" · ");
                st.push_str(&stamp);
                (vals, st, false)
            }
            Err(err) => {
                let (vals, st) = if let Some((prev_vals, observed)) = &self.api_reading {
                    (
                        prev_vals.clone(),
                        format!("{err} · 前回の API 取得値 {observed}"),
                    )
                } else {
                    let cached = get_cache();
                    let source = if cached.is_some() {
                        "マウントのキャッシュ（最大12時間）"
                    } else {
                        "容量不明"
                    };
                    (
                        cached.unwrap_or_default(),
                        format!("{err} · {source} · 確認 {stamp}"),
                    )
                };
                (vals, st, true)
            }
        };

        if get_mount().as_deref() != Some(mid.as_str()) {
            self.mount_id = None;
            self.last = None;
            self.api_reading = None;
            return None;
        }

        self.next_poll = Some(Instant::now() + Duration::from_secs(300));
        let sample = DriveSample {
            used: values.used,
            total: values.total,
            free: values.free,
            drive_used: values.drive_used,
            name: "Google Drive".to_string(),
            mount: MOUNT.to_string(),
            stale,
            status,
        };
        self.last = Some(sample.clone());
        Some(sample)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    #[test]
    fn distinct_drive_and_account_usage_and_missing_quota() {
        let a = parse_about_output(br#"{"total":100,"free":20,"used":12,"other":68}"#).unwrap();
        assert_eq!(
            a,
            DriveValues {
                total: Some(100),
                free: Some(20),
                used: Some(80),
                drive_used: Some(12),
            }
        );
        let b = parse_about_output(br#"{"used":0}"#).unwrap();
        assert_eq!(
            b,
            DriveValues {
                drive_used: Some(0),
                ..DriveValues::default()
            }
        );
        let c = parse_about_output(b"{}").unwrap();
        assert_eq!(c, DriveValues::default());
    }

    #[test]
    fn mount_cache_rejects_unknown_capacity_sentinel() {
        let one_tib = parse_stat_output(b"4096 268435456 268435455").unwrap();
        assert_eq!(one_tib.used, Some(4096));
        assert!(parse_stat_output(b"4096 274877906944 274877906944").is_none());
    }

    #[test]
    fn throttle_and_preserve_observation_on_failure_but_clear_on_unmount() {
        let mut reader = GoogleDriveStorage::new();
        let actual = DriveValues {
            total: Some(100),
            free: Some(10),
            used: Some(90),
            drive_used: Some(8),
        };
        let mounted = Cell::new(true);
        let about_calls = Cell::new(0usize);
        let cache_calls = Cell::new(0usize);
        let answers = RefCell::new(vec![Ok(actual), Err("照会制限".to_string())]);

        let get_m = || mounted.get().then(|| "17".to_string());
        let get_a = || {
            about_calls.set(about_calls.get() + 1);
            answers.borrow_mut().remove(0)
        };
        let get_c = || {
            cache_calls.set(cache_calls.get() + 1);
            None
        };

        let first = reader.sample_with(&get_m, &get_a, &get_c).unwrap();
        assert_eq!(reader.sample_with(&get_m, &get_a, &get_c), Some(first));
        assert_eq!(about_calls.get(), 1);

        reader.next_poll = None;
        let stale = reader.sample_with(&get_m, &get_a, &get_c).unwrap();
        assert_eq!(stale.used, Some(90));
        assert!(stale.stale);
        assert!(stale.status.contains("前回の API 取得値"));
        assert_eq!(cache_calls.get(), 0);

        mounted.set(false);
        assert!(reader.sample_with(&get_m, &get_a, &get_c).is_none());
    }

    #[test]
    fn rate_limit_uses_only_verified_mount_cache() {
        let mut reader = GoogleDriveStorage::new();
        let cache = DriveValues {
            total: Some(100),
            free: Some(10),
            used: Some(90),
            drive_used: None,
        };
        let row = reader
            .sample_with(
                &|| Some("17".to_string()),
                &|| Err("Google API の照会回数制限".to_string()),
                &|| Some(cache.clone()),
            )
            .unwrap();
        assert!(row.stale);
        assert!(row.status.contains("照会回数制限"));
        assert!(row.status.contains("マウントのキャッシュ"));
        assert_eq!(row.drive_used, None);
        assert_eq!(row.used, Some(90));
    }
}
