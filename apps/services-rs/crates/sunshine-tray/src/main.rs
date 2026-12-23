//! Sunshine 配信の起動設定をログインごとに復元し、システムトレイから操作する。
//!
//! 使い方: sunshine-tray <sunshine-control の絶対パス> <marker 相対パス> <管理画面 URL>

use futures_util::StreamExt;
use ksni::TrayMethods;
use ksni::{Category, MenuItem, ToolTip, Tray};
use std::env;
use std::path::PathBuf;
use std::process::{ExitCode, Stdio};
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::mpsc;
use zbus::zvariant::OwnedObjectPath;
use zbus::{Connection, Proxy};

#[derive(Debug, Clone, PartialEq, Eq)]
struct State {
    active_state: String,
    enabled: bool,
    busy: bool,
    show_error: bool,
}

struct SunshineTray {
    url: String,
    state: State,
    actions: mpsc::UnboundedSender<&'static str>,
}

impl SunshineTray {
    fn status_label(state: &State) -> String {
        let jp = match state.active_state.as_str() {
            "active" => "稼働中",
            "inactive" => "停止中",
            "activating" => "起動中",
            "deactivating" => "停止処理中",
            "failed" => "起動失敗",
            other => other,
        };
        let autostart = if state.enabled { "オン" } else { "オフ" };
        format!("Sunshine {jp}（自動起動{autostart}）")
    }

    fn trigger_change(&mut self, mode: &'static str) {
        if !self.state.busy {
            self.state.busy = self.actions.send(mode).is_ok();
            self.state.show_error = !self.state.busy;
        }
    }

    fn open_web(&self) {
        let url = self.url.clone();
        tokio::spawn(async move {
            let launched = Command::new("gio")
                .args(["open", &url])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await
                .map(|s| s.success())
                .unwrap_or(false);
            if !launched {
                let _ = Command::new("xdg-open")
                    .arg(&url)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .await;
            }
        });
    }
}

impl Tray for SunshineTray {
    fn id(&self) -> String {
        "sunshine-control".into()
    }

    fn title(&self) -> String {
        "Sunshine".into()
    }

    fn category(&self) -> Category {
        Category::ApplicationStatus
    }

    fn icon_name(&self) -> String {
        let st = &self.state;
        if st.active_state == "active" {
            "weather-clear-symbolic".into()
        } else {
            "weather-clear-night-symbolic".into()
        }
    }

    fn tool_tip(&self) -> ToolTip {
        let st = &self.state;
        ToolTip {
            title: Self::status_label(st),
            ..Default::default()
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let st = &self.state;
        let active = st.active_state == "active";
        let can_on = !st.busy && !(active && st.enabled);
        let can_off =
            !st.busy && (st.enabled || !matches!(st.active_state.as_str(), "inactive" | "failed"));

        let mut items = vec![
            ksni::menu::StandardItem {
                label: Self::status_label(st),
                enabled: false,
                ..Default::default()
            }
            .into(),
            ksni::menu::StandardItem {
                label: "有効にする".into(),
                enabled: can_on,
                activate: Box::new(|this: &mut Self| this.trigger_change("on")),
                ..Default::default()
            }
            .into(),
            ksni::menu::StandardItem {
                label: "無効にする".into(),
                enabled: can_off,
                activate: Box::new(|this: &mut Self| this.trigger_change("off")),
                ..Default::default()
            }
            .into(),
            ksni::menu::StandardItem {
                label: "管理画面を開く".into(),
                enabled: active,
                activate: Box::new(|this: &mut Self| this.open_web()),
                ..Default::default()
            }
            .into(),
        ];

        if st.show_error {
            items.push(
                ksni::menu::StandardItem {
                    label: "操作に失敗しました。もう一度お試しください".into(),
                    enabled: false,
                    ..Default::default()
                }
                .into(),
            );
        }
        items
    }
}

fn user_config_dir() -> PathBuf {
    if let Ok(xdg) = env::var("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg);
        }
    }
    let home = env::var("HOME").unwrap_or_default();
    PathBuf::from(home).join(".config")
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().collect();
    let control = &args[1];
    let marker = user_config_dir().join(&args[2]);
    let conn = Connection::session().await?;
    let manager = Proxy::new(
        &conn,
        "org.freedesktop.systemd1",
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
    )
    .await?;
    manager.call::<_, _, ()>("Subscribe", &()).await?;
    let path: OwnedObjectPath = manager.call("LoadUnit", &("sunshine.service",)).await?;
    let unit = Proxy::new(
        &conn,
        "org.freedesktop.systemd1",
        path,
        "org.freedesktop.systemd1.Unit",
    )
    .await?;
    let mut changes = unit.receive_property_changed::<String>("ActiveState").await;
    let (actions, mut requests) = mpsc::unbounded_channel();
    let mut enabled = marker.exists();
    let tray = SunshineTray {
        url: args[3].clone(),
        state: State {
            active_state: unit.get_property("ActiveState").await?,
            enabled,
            busy: false,
            show_error: false,
        },
        actions,
    };
    let handle = tray.assume_sni_available(true).spawn().await?;
    // The control script and external tools can update the marker independently
    // of the unit. Only stat the file on this timer. systemd pushes ActiveState.
    let mut marker_timer = tokio::time::interval(Duration::from_secs(2));
    marker_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            change = changes.next() => {
                let state = change.ok_or("systemd property stream ended")?.get().await?;
                handle.update(|tray| tray.state.active_state = state).await;
            }
            _ = marker_timer.tick() => {
                let exists = marker.exists();
                if exists != enabled {
                    enabled = exists;
                    handle.update(|tray| tray.state.enabled = enabled).await;
                }
            }
            Some(mode) = requests.recv() => {
                let ok = Command::new(control).arg(mode).status().await.is_ok_and(|s| s.success());
                enabled = marker.exists();
                handle.update(|tray| {
                    tray.state.enabled = enabled;
                    tray.state.busy = false;
                    tray.state.show_error = !ok;
                }).await;
            }
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    if env::args().len() != 4 {
        eprintln!("usage: sunshine-tray CONTROL MARKER URL");
        return ExitCode::from(2);
    }
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("sunshine-tray: {err}");
            ExitCode::FAILURE
        }
    }
}
