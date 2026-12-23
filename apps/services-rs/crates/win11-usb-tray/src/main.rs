//! ログイン中のホストから win11 の USB 機器を選択するシステムトレイ。
//!
//! 使い方: win11-usb-tray [zenity のパス]

use ksni::blocking::TrayMethods;
use ksni::{Category, MenuItem, ToolTip, Tray};
use std::env;
use std::process::{Command, ExitCode, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use win11_libvirt::usb::{set_attached, snapshot, Device};

#[derive(Debug, Clone, PartialEq, Eq)]
struct State {
    scanning: bool,
    changing: bool,
    running: bool,
    devices: Vec<Device>,
    scan_message: String,
}

struct UsbTray {
    zenity: String,
    state: Arc<Mutex<State>>,
    handle: Arc<Mutex<Option<ksni::blocking::Handle<Self>>>>,
}

impl UsbTray {
    fn device_label(dev: &Device) -> String {
        if dev.missing() {
            dev.name.clone()
        } else {
            format!("{}（ポート {}）", dev.name, dev.port)
        }
    }

    fn status_line(st: &State) -> String {
        let status = if !st.scan_message.is_empty() {
            st.scan_message.as_str()
        } else if st.changing {
            "接続先を切り替え中…"
        } else if st.running {
            "稼働中"
        } else {
            "停止中（起動後に接続できます）"
        };
        format!("Windows 11 USB · {status}")
    }

    fn trigger_refresh(&self) {
        {
            let mut st = self.state.lock().unwrap();
            if st.scanning || st.changing {
                return;
            }
            st.scanning = true;
        }
        let state = Arc::clone(&self.state);
        let handle_slot = Arc::clone(&self.handle);
        thread::spawn(move || {
            let res = snapshot();
            let mut changed = false;
            {
                let mut st = state.lock().unwrap();
                st.scanning = false;
                if !st.changing {
                    let (running, devices, msg) = match res {
                        Ok((r, d)) => (r, d, String::new()),
                        Err(err) => (false, Vec::new(), format!("一覧を取得できません：{err}")),
                    };
                    if st.running != running || st.devices != devices || st.scan_message != msg {
                        st.running = running;
                        st.devices = devices;
                        st.scan_message = msg;
                        changed = true;
                    }
                }
            }
            if changed {
                if let Some(h) = handle_slot.lock().unwrap().as_ref() {
                    h.update(|_| {});
                }
            }
        });
    }

    fn confirm_dialog(zenity: &str, dev: &Device) -> bool {
        let action = if dev.attached {
            "ホストに戻す"
        } else {
            "Windows に接続する"
        };
        let detail = if dev.attached {
            "ストレージの場合は、先に Windows で「安全な取り外し」を行ってください。"
        } else {
            "接続中、この機器はホストで使えなくなります。入力機器の場合はホストを操作する別の手段を確保してください。"
        };
        let text = format!("{} を{action}？\n\n{detail}", Self::device_label(dev));
        Command::new(zenity)
            .args([
                "--question",
                "--title=Windows 11 USB",
                "--text",
                &text,
                "--ok-label",
                action,
                "--cancel-label=キャンセル",
                "--default-cancel",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    fn error_dialog(zenity: &str, err: &str) {
        let text = format!("USB の接続先を切り替えられませんでした\n\n{err}");
        let _ = Command::new(zenity)
            .args([
                "--error",
                "--title=Windows 11 USB",
                "--text",
                &text,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    fn trigger_change(&self, dev: Device) {
        {
            let mut st = self.state.lock().unwrap();
            if st.changing {
                return;
            }
            st.changing = true;
        }
        let zenity = self.zenity.clone();
        let state = Arc::clone(&self.state);
        let handle_slot = Arc::clone(&self.handle);

        thread::spawn(move || {
            if dev.sensitive && !Self::confirm_dialog(&zenity, &dev) {
                {
                    let mut st = state.lock().unwrap();
                    st.changing = false;
                }
                if let Some(h) = handle_slot.lock().unwrap().as_ref() {
                    h.update(|_| {});
                }
                return;
            }

            if let Some(h) = handle_slot.lock().unwrap().as_ref() {
                h.update(|_| {});
            }

            if let Err(err) = set_attached(&dev, !dev.attached) {
                Self::error_dialog(&zenity, &err);
            }

            {
                let mut st = state.lock().unwrap();
                st.changing = false;
                st.scan_message = "接続先を確認中…".into();
                st.scanning = true;
            }
            if let Some(h) = handle_slot.lock().unwrap().as_ref() {
                h.update(|_| {});
            }

            let res = snapshot();
            {
                let mut st = state.lock().unwrap();
                st.scanning = false;
                match res {
                    Ok((r, d)) => {
                        st.running = r;
                        st.devices = d;
                        st.scan_message.clear();
                    }
                    Err(err) => {
                        st.running = false;
                        st.devices.clear();
                        st.scan_message = format!("一覧を取得できません：{err}");
                    }
                }
            }
            if let Some(h) = handle_slot.lock().unwrap().as_ref() {
                h.update(|_| {});
            }
        });
    }
}

impl Tray for UsbTray {
    fn id(&self) -> String {
        "win11-usb".into()
    }

    fn title(&self) -> String {
        "Windows 11 USB".into()
    }

    fn category(&self) -> Category {
        Category::Hardware
    }

    fn icon_name(&self) -> String {
        "drive-harddisk-usb-symbolic".into()
    }

    fn tool_tip(&self) -> ToolTip {
        let st = self.state.lock().unwrap();
        ToolTip {
            title: Self::status_line(&st),
            ..Default::default()
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let st = self.state.lock().unwrap().clone();
        let mut items: Vec<MenuItem<Self>> = Vec::new();

        items.push(
            ksni::menu::StandardItem {
                label: Self::status_line(&st),
                enabled: false,
                ..Default::default()
            }
            .into(),
        );

        if st.scan_message.is_empty() && st.devices.is_empty() {
            items.push(
                ksni::menu::StandardItem {
                    label: "接続できる USB 機器が見つかりません".into(),
                    enabled: false,
                    ..Default::default()
                }
                .into(),
            );
        }

        let selectable: Vec<&Device> = st.devices.iter().filter(|d| d.blocked.is_empty()).collect();
        let groups: [(&str, Vec<&Device>); 3] = [
            (
                "Windows 側 · ホストに戻す",
                selectable
                    .iter()
                    .copied()
                    .filter(|d| d.attached && !d.missing())
                    .collect(),
            ),
            (
                "ホスト側 · Windows に接続する",
                selectable.iter().copied().filter(|d| !d.attached).collect(),
            ),
            (
                "取り外し済み · 割り当てを解除",
                selectable.iter().copied().filter(|d| d.missing()).collect(),
            ),
        ];

        for (heading, group_devs) in groups {
            if group_devs.is_empty() {
                continue;
            }
            items.push(MenuItem::Separator);
            items.push(
                ksni::menu::StandardItem {
                    label: heading.into(),
                    enabled: false,
                    ..Default::default()
                }
                .into(),
            );
            for dev in group_devs {
                let label = Self::device_label(dev);
                if st.running {
                    let dev_clone = dev.clone();
                    items.push(
                        ksni::menu::StandardItem {
                            label,
                            enabled: !st.changing,
                            activate: Box::new(move |this: &mut Self| {
                                this.trigger_change(dev_clone.clone());
                            }),
                            ..Default::default()
                        }
                        .into(),
                    );
                } else {
                    items.push(
                        ksni::menu::StandardItem {
                            label,
                            enabled: false,
                            ..Default::default()
                        }
                        .into(),
                    );
                }
            }
        }

        let blocked: Vec<&Device> = st.devices.iter().filter(|d| !d.blocked.is_empty()).collect();
        if !blocked.is_empty() {
            items.push(MenuItem::Separator);
            items.push(
                ksni::menu::StandardItem {
                    label: "選択できない機器".into(),
                    enabled: false,
                    ..Default::default()
                }
                .into(),
            );
            for dev in blocked {
                items.push(
                    ksni::menu::StandardItem {
                        label: format!("{} · {}", Self::device_label(dev), dev.blocked),
                        enabled: false,
                        ..Default::default()
                    }
                    .into(),
                );
            }
        }

        items.push(MenuItem::Separator);
        items.push(
            ksni::menu::StandardItem {
                label: "一覧を更新".into(),
                enabled: !st.changing,
                activate: Box::new(|this: &mut Self| this.trigger_refresh()),
                ..Default::default()
            }
            .into(),
        );

        items
    }
}

fn main() -> ExitCode {
    let zenity = env::args().nth(1).unwrap_or_else(|| "zenity".into());

    let state = Arc::new(Mutex::new(State {
        scanning: false,
        changing: false,
        running: false,
        devices: Vec::new(),
        scan_message: "USB 機器を確認中…".into(),
    }));
    let handle_slot: Arc<Mutex<Option<ksni::blocking::Handle<UsbTray>>>> =
        Arc::new(Mutex::new(None));

    let tray = UsbTray {
        zenity,
        state: Arc::clone(&state),
        handle: Arc::clone(&handle_slot),
    };

    // GNOME publishes its watcher asynchronously after graphical-session.target.
    let handle = match tray.assume_sni_available(true).spawn() {
        Ok(h) => h,
        Err(err) => {
            eprintln!("win11-usb-tray: failed to register tray: {err}");
            return ExitCode::from(1);
        }
    };
    *handle_slot.lock().unwrap() = Some(handle.clone());

    loop {
        let should_scan = {
            let mut st = state.lock().unwrap();
            if !st.scanning && !st.changing {
                st.scanning = true;
                true
            } else {
                false
            }
        };
        if should_scan {
            let res = snapshot();
            let mut changed = false;
            {
                let mut st = state.lock().unwrap();
                st.scanning = false;
                if !st.changing {
                    let (running, devices, msg) = match res {
                        Ok((r, d)) => (r, d, String::new()),
                        Err(err) => (false, Vec::new(), format!("一覧を取得できません：{err}")),
                    };
                    if st.running != running || st.devices != devices || st.scan_message != msg {
                        st.running = running;
                        st.devices = devices;
                        st.scan_message = msg;
                        changed = true;
                    }
                }
            }
            if changed {
                handle.update(|_| {});
            }
        }
        thread::sleep(Duration::from_secs(5));
    }
}
