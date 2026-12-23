//! BlueZ 既定エージェント (org.bluez.Agent1) と macOS 互換 Bluetooth トレイ。
//!
//! blueman-applet / blueman-tray (Python) を置き換え、ペアリング確認・パスキー入力・
//! 電源オンオフ (rfkill 連動)・接続済みデバイスの切り替えを提供する。

use futures_util::StreamExt;
use ksni::TrayMethods;
use ksni::{Category, MenuItem, ToolTip, Tray};
use std::collections::HashMap;
use std::env;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

const BLUEZ_BUS: &str = "org.bluez";
const AGENT_PATH: &str = "/org/nixos/BluetoothAgent";
const AGENT_CAPABILITY: &str = "KeyboardDisplay";

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.bluez.Error")]
enum BluezError {
    #[zbus(error)]
    ZBus(zbus::Error),
    Rejected(String),
    Canceled(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DeviceEntry {
    path: String,
    name: String,
    connected: bool,
    trusted: bool,
    battery: Option<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct BluetoothSnapshot {
    adapter_path: Option<String>,
    powered: bool,
    discoverable: bool,
    devices: Vec<DeviceEntry>,
}

impl BluetoothSnapshot {
    fn connected_count(&self) -> usize {
        self.devices.iter().filter(|d| d.connected).count()
    }
}

#[derive(Clone)]
struct Tools {
    zenity: String,
    rfkill: String,
    settings: String,
}

impl Tools {
    fn from_env() -> Self {
        let env_or = |key: &str, default: &str| {
            env::var(key)
                .ok()
                .filter(|v| !v.trim().is_empty())
                .unwrap_or_else(|| default.to_string())
        };
        Self {
            zenity: env_or("ZENITY_BIN", "zenity"),
            rfkill: env_or("RFKILL_BIN", "rfkill"),
            settings: env_or("SYSTEM_SETTINGS_BIN", "nixos-system-settings"),
        }
    }
}

struct BluezAgent {
    conn: zbus::Connection,
    tools: Tools,
    active_dialog_pid: Arc<Mutex<Option<u32>>>,
}

impl BluezAgent {
    async fn device_name(&self, device: &ObjectPath<'_>) -> String {
        let Ok(proxy) = zbus::Proxy::new(
            &self.conn,
            BLUEZ_BUS,
            device.as_ref(),
            "org.freedesktop.DBus.Properties",
        )
        .await
        else {
            return device.as_str().rsplit('/').next().unwrap_or("Bluetooth 機器").to_string();
        };

        for prop in ["Alias", "Name"] {
            if let Ok(val) = proxy
                .call::<_, _, OwnedValue>("Get", &("org.bluez.Device1", prop))
                .await
            {
                if let Some(s) = value_as_string(&val) {
                    if !s.trim().is_empty() {
                        return s;
                    }
                }
            }
        }
        device
            .as_str()
            .rsplit('/')
            .next()
            .unwrap_or("Bluetooth 機器")
            .to_string()
    }

    async fn device_trusted(&self, device: &ObjectPath<'_>) -> bool {
        let Ok(proxy) = zbus::Proxy::new(
            &self.conn,
            BLUEZ_BUS,
            device.as_ref(),
            "org.freedesktop.DBus.Properties",
        )
        .await
        else {
            return false;
        };
        proxy
            .call::<_, _, OwnedValue>("Get", &("org.bluez.Device1", "Trusted"))
            .await
            .ok()
            .and_then(|v| value_as_bool(&v))
            .unwrap_or(false)
    }

    async fn run_zenity(&self, args: &[&str]) -> Result<String, BluezError> {
        let child = tokio::process::Command::new(&self.tools.zenity)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| BluezError::Rejected(format!("ダイアログを起動できませんでした: {e}")))?;

        if let Some(pid) = child.id() {
            *self.active_dialog_pid.lock().unwrap() = Some(pid);
        }

        let output = child.wait_with_output().await;
        *self.active_dialog_pid.lock().unwrap() = None;

        let out = output.map_err(|e| BluezError::Rejected(format!("待機に失敗しました: {e}")))?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
        } else {
            Err(BluezError::Rejected("ユーザーが拒否しました".to_string()))
        }
    }

    fn spawn_zenity_info(&self, title: &str, text: &str) {
        let _ = Command::new(&self.tools.zenity)
            .args([
                "--info",
                "--title",
                title,
                "--text",
                text,
                "--timeout=15",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

#[zbus::interface(name = "org.bluez.Agent1")]
impl BluezAgent {
    async fn release(&self) {
        self.cancel().await;
    }

    async fn request_pin_code(&self, device: ObjectPath<'_>) -> Result<String, BluezError> {
        let name = self.device_name(&device).await;
        let text = format!("{name} の PIN コードを入力してください:");
        let pin = self
            .run_zenity(&["--entry", "--title", "Bluetooth ペアリング", "--text", &text])
            .await?;
        if pin.is_empty() {
            return Err(BluezError::Rejected("空の PIN コード".to_string()));
        }
        Ok(pin)
    }

    async fn display_pin_code(&self, device: ObjectPath<'_>, pincode: &str) {
        let name = self.device_name(&device).await;
        let text = format!("{name} で次の PIN コードを入力してください:\n\n{pincode}");
        self.spawn_zenity_info("Bluetooth ペアリング", &text);
    }

    async fn request_passkey(&self, device: ObjectPath<'_>) -> Result<u32, BluezError> {
        let name = self.device_name(&device).await;
        let text = format!("{name} の 6 桁パスキーを入力してください:");
        let raw = self
            .run_zenity(&["--entry", "--title", "Bluetooth パスキー入力", "--text", &text])
            .await?;
        raw.trim()
            .parse::<u32>()
            .map_err(|_| BluezError::Rejected("無効なパスキー形式".to_string()))
    }

    async fn display_passkey(&self, device: ObjectPath<'_>, passkey: u32, entered: u16) {
        if entered == 0 {
            let name = self.device_name(&device).await;
            let text = format!("{name} で次のパスキーを入力してください:\n\n{passkey:06}");
            self.spawn_zenity_info("Bluetooth パスキー表示", &text);
        }
    }

    async fn request_confirmation(
        &self,
        device: ObjectPath<'_>,
        passkey: u32,
    ) -> Result<(), BluezError> {
        let name = self.device_name(&device).await;
        let text = format!("{name} とペアリングしますか？\n\nパスキー: {passkey:06}");
        self.run_zenity(&[
            "--question",
            "--title",
            "Bluetooth ペアリングの確認",
            "--ok-label",
            "ペアリング",
            "--cancel-label",
            "拒否",
            "--text",
            &text,
        ])
        .await
        .map(|_| ())
    }

    async fn request_authorization(&self, device: ObjectPath<'_>) -> Result<(), BluezError> {
        let name = self.device_name(&device).await;
        let text = format!("{name} からの Bluetooth 接続を許可しますか？");
        self.run_zenity(&[
            "--question",
            "--title",
            "Bluetooth 接続の承認",
            "--ok-label",
            "許可",
            "--cancel-label",
            "拒否",
            "--text",
            &text,
        ])
        .await
        .map(|_| ())
    }

    async fn authorize_service(
        &self,
        device: ObjectPath<'_>,
        uuid: &str,
    ) -> Result<(), BluezError> {
        if self.device_trusted(&device).await {
            return Ok(());
        }
        let name = self.device_name(&device).await;
        let text = format!("{name} のサービス ({uuid}) への接続を許可しますか？");
        self.run_zenity(&[
            "--question",
            "--title",
            "Bluetooth サービスの許可",
            "--ok-label",
            "許可",
            "--cancel-label",
            "拒否",
            "--text",
            &text,
        ])
        .await
        .map(|_| ())
    }

    async fn cancel(&self) {
        if let Some(pid) = self.active_dialog_pid.lock().unwrap().take() {
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGTERM);
            }
        }
    }
}

fn value_as_string(v: &Value<'_>) -> Option<String> {
    match v {
        Value::Str(s) => Some(s.as_str().to_string()),
        Value::Value(inner) => value_as_string(inner),
        _ => None,
    }
}

fn value_as_bool(v: &Value<'_>) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::Value(inner) => value_as_bool(inner),
        _ => None,
    }
}

fn value_as_u8(v: &Value<'_>) -> Option<u8> {
    match v {
        Value::U8(n) => Some(*n),
        Value::U32(n) => u8::try_from(*n).ok(),
        Value::Value(inner) => value_as_u8(inner),
        _ => None,
    }
}

type ManagedObjects = HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>>;

fn parse_managed_objects(objects: &ManagedObjects) -> BluetoothSnapshot {
    let mut adapters: Vec<(String, bool, bool)> = Vec::new();
    let mut devices: Vec<DeviceEntry> = Vec::new();

    for (path, ifaces) in objects {
        if let Some(adapter) = ifaces.get("org.bluez.Adapter1") {
            let powered = adapter
                .get("Powered")
                .and_then(|v| value_as_bool(v))
                .unwrap_or(false);
            let discoverable = adapter
                .get("Discoverable")
                .and_then(|v| value_as_bool(v))
                .unwrap_or(false);
            adapters.push((path.as_str().to_string(), powered, discoverable));
        }
        if let Some(dev) = ifaces.get("org.bluez.Device1") {
            let paired = dev
                .get("Paired")
                .and_then(|v| value_as_bool(v))
                .unwrap_or(false);
            if !paired {
                continue;
            }
            let name = dev
                .get("Alias")
                .and_then(|v| value_as_string(v))
                .or_else(|| dev.get("Name").and_then(|v| value_as_string(v)))
                .unwrap_or_else(|| path.as_str().rsplit('/').next().unwrap_or("デバイス").to_string());
            let connected = dev
                .get("Connected")
                .and_then(|v| value_as_bool(v))
                .unwrap_or(false);
            let trusted = dev
                .get("Trusted")
                .and_then(|v| value_as_bool(v))
                .unwrap_or(false);
            let battery = ifaces
                .get("org.bluez.Battery1")
                .and_then(|b| b.get("Percentage"))
                .and_then(|v| value_as_u8(v));
            devices.push(DeviceEntry {
                path: path.as_str().to_string(),
                name,
                connected,
                trusted,
                battery,
            });
        }
    }

    adapters.sort_by(|a, b| a.0.cmp(&b.0));
    devices.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    let (adapter_path, powered, discoverable) = adapters
        .into_iter()
        .next()
        .map(|(p, pw, d)| (Some(p), pw, d))
        .unwrap_or((None, false, false));

    BluetoothSnapshot {
        adapter_path,
        powered,
        discoverable,
        devices,
    }
}

async fn query_snapshot(conn: &zbus::Connection) -> zbus::Result<BluetoothSnapshot> {
    let proxy = zbus::Proxy::new(
        conn,
        BLUEZ_BUS,
        "/",
        "org.freedesktop.DBus.ObjectManager",
    )
    .await?;
    let objects: ManagedObjects = proxy.call("GetManagedObjects", &()).await?;
    Ok(parse_managed_objects(&objects))
}

async fn register_default_agent(conn: &zbus::Connection) -> Result<(), zbus::Error> {
    let proxy = zbus::Proxy::new(
        conn,
        BLUEZ_BUS,
        "/org/bluez",
        "org.bluez.AgentManager1",
    )
    .await?;
    let path = ObjectPath::try_from(AGENT_PATH)?;
    match proxy
        .call::<_, _, ()>("RegisterAgent", &(path.as_ref(), AGENT_CAPABILITY))
        .await
    {
        Ok(()) => {}
        Err(e) if e.to_string().contains("AlreadyExists") => {}
        Err(e) => return Err(e),
    }
    proxy
        .call::<_, _, ()>("RequestDefaultAgent", &(path,))
        .await?;
    Ok(())
}

struct BluetoothTray {
    tools: Tools,
    snapshot: Arc<BluetoothSnapshot>,
    conn: zbus::Connection,
    refresh_tx: tokio::sync::mpsc::Sender<()>,
}

impl BluetoothTray {
    fn status_text(snap: &BluetoothSnapshot) -> String {
        if snap.adapter_path.is_none() {
            return "Bluetooth アダプターなし".to_string();
        }
        if !snap.powered {
            return "Bluetooth: オフ".to_string();
        }
        let connected = snap.connected_count();
        if connected == 0 {
            "Bluetooth: オン".to_string()
        } else {
            format!("Bluetooth: オン（{connected}台接続中）")
        }
    }

    fn toggle_power(&self, adapter_path: String, enable: bool) {
        let rfkill = self.tools.rfkill.clone();
        let refresh_tx = self.refresh_tx.clone();
        let conn = self.conn.clone();
        tokio::spawn(async move {
            if enable {
                let _ = tokio::process::Command::new(&rfkill)
                    .args(["unblock", "bluetooth"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .await;
            }
            if let Ok(proxy) = zbus::Proxy::new(
                &conn,
                BLUEZ_BUS,
                adapter_path.as_str(),
                "org.freedesktop.DBus.Properties",
            )
            .await
            {
                let val = Value::from(enable);
                let _ = proxy
                    .call::<_, _, ()>("Set", &("org.bluez.Adapter1", "Powered", val))
                    .await;
            }
            let _ = refresh_tx.try_send(());
        });
    }

    fn toggle_device(&self, dev_path: String, currently_connected: bool) {
        let refresh_tx = self.refresh_tx.clone();
        let conn = self.conn.clone();
        tokio::spawn(async move {
            if let Ok(proxy) =
                zbus::Proxy::new(&conn, BLUEZ_BUS, dev_path.as_str(), "org.bluez.Device1").await
            {
                let method = if currently_connected {
                    "Disconnect"
                } else {
                    "Connect"
                };
                let _ = proxy.call::<_, _, ()>(method, &()).await;
            }
            let _ = refresh_tx.try_send(());
        });
    }

    fn open_settings(&self) {
        let bin = self.tools.settings.clone();
        std::thread::spawn(move || {
            let _ = Command::new(&bin)
                .arg("bluetooth")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        });
    }
}

impl Tray for BluetoothTray {
    fn id(&self) -> String {
        // desktop/ringo/ui/dconf-settings.nix の macos-tray-bluetooth-symbolic 置換と一致させる
        "blueman".into()
    }

    fn title(&self) -> String {
        "Bluetooth".into()
    }

    fn category(&self) -> Category {
        Category::Hardware
    }

    fn icon_name(&self) -> String {
        let snap = &self.snapshot;
        if snap.powered {
            "bluetooth-active-symbolic".into()
        } else {
            "bluetooth-disabled-symbolic".into()
        }
    }

    fn tool_tip(&self) -> ToolTip {
        let snap = &self.snapshot;
        ToolTip {
            title: Self::status_text(snap),
            ..Default::default()
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let snap = &self.snapshot;
        let mut items: Vec<MenuItem<Self>> = Vec::new();

        items.push(
            ksni::menu::StandardItem {
                label: Self::status_text(snap),
                enabled: false,
                ..Default::default()
            }
            .into(),
        );

        if let Some(adapter_path) = snap.adapter_path.clone() {
            let next_enable = !snap.powered;
            let toggle_label = if snap.powered {
                "Bluetooth をオフにする"
            } else {
                "Bluetooth をオンにする"
            };
            items.push(
                ksni::menu::StandardItem {
                    label: toggle_label.into(),
                    enabled: true,
                    activate: Box::new(move |this: &mut Self| {
                        this.toggle_power(adapter_path.clone(), next_enable)
                    }),
                    ..Default::default()
                }
                .into(),
            );
        }

        if !snap.devices.is_empty() {
            items.push(MenuItem::Separator);
            for dev in &snap.devices {
                let mut label = if dev.connected {
                    format!("✓ {}", dev.name)
                } else {
                    dev.name.clone()
                };
                if let Some(pct) = dev.battery {
                    label.push_str(&format!(" ({pct}%)"));
                }
                let path = dev.path.clone();
                let connected = dev.connected;
                items.push(
                    ksni::menu::StandardItem {
                        label,
                        enabled: snap.powered || connected,
                        activate: Box::new(move |this: &mut Self| {
                            this.toggle_device(path.clone(), connected)
                        }),
                        ..Default::default()
                    }
                    .into(),
                );
            }
        }

        items.push(MenuItem::Separator);
        items.push(
            ksni::menu::StandardItem {
                label: "Bluetooth 設定を開く…".into(),
                enabled: true,
                activate: Box::new(|this: &mut Self| this.open_settings()),
                ..Default::default()
            }
            .into(),
        );

        items
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let conn = zbus::Connection::system().await?;
    let tools = Tools::from_env();
    let agent = BluezAgent {
        conn: conn.clone(),
        tools: tools.clone(),
        active_dialog_pid: Arc::new(Mutex::new(None)),
    };
    conn.object_server().at(AGENT_PATH, agent).await?;

    // Subscribe before taking the first snapshot so changes during login are retained.
    let dbus = zbus::fdo::DBusProxy::new(&conn).await?;
    let mut owners = dbus
        .receive_name_owner_changed_with_args(&[(0, BLUEZ_BUS)])
        .await?;
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(BLUEZ_BUS)?
        .build();
    let mut signals = zbus::MessageStream::for_match_rule(rule, &conn, None).await?;
    let (refresh_tx, mut refresh_rx) = tokio::sync::mpsc::channel(1);
    let wake = refresh_tx.clone();
    let mut watcher = tokio::spawn(async move {
        while let Some(signal) = signals.next().await {
            let msg = signal?;
            if matches!(
                msg.header().member().map(|m| m.as_str()),
                Some("PropertiesChanged" | "InterfacesAdded" | "InterfacesRemoved")
            ) {
                let _ = wake.try_send(());
            }
        }
        Ok::<(), zbus::Error>(())
    });

    // BlueZ may not own its name yet. Its next acquisition also covers daemon restarts.
    let mut current = Arc::new(match register_default_agent(&conn).await {
        Ok(()) => query_snapshot(&conn).await?,
        Err(e) if dbus.name_has_owner(BLUEZ_BUS.try_into()?).await? => return Err(e.into()),
        Err(_) => BluetoothSnapshot::default(),
    });
    let handle = BluetoothTray {
        tools,
        snapshot: current.clone(),
        conn: conn.clone(),
        refresh_tx,
    }
    .assume_sni_available(true)
    .spawn()
    .await?;

    loop {
        let next = tokio::select! {
            signal = owners.next() => {
                let owner = signal.ok_or("Bluetooth owner subscription closed")?;
                if owner.args()?.new_owner.is_none() {
                    BluetoothSnapshot::default()
                } else {
                    register_default_agent(&conn).await?;
                    query_snapshot(&conn).await?
                }
            }
            Some(()) = refresh_rx.recv() => query_snapshot(&conn).await?,
            result = &mut watcher => {
                result??;
                return Err("Bluetooth signal subscription closed".into());
            }
            _ = tokio::signal::ctrl_c() => return Ok(()),
        };
        if *current != next {
            current = Arc::new(next);
            handle.update(|tray| tray.snapshot = Arc::clone(&current)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_adapter_and_sorted_paired_devices() {
        let mut objs: ManagedObjects = HashMap::new();

        let mut adapter_props = HashMap::new();
        adapter_props.insert("Powered".to_string(), OwnedValue::from(true));
        adapter_props.insert("Discoverable".to_string(), OwnedValue::from(false));
        let mut adapter_ifaces = HashMap::new();
        adapter_ifaces.insert("org.bluez.Adapter1".to_string(), adapter_props);
        objs.insert(
            OwnedObjectPath::try_from("/org/bluez/hci0").unwrap(),
            adapter_ifaces,
        );

        let mut dev1_props = HashMap::new();
        dev1_props.insert("Paired".to_string(), OwnedValue::from(true));
        dev1_props.insert("Connected".to_string(), OwnedValue::from(false));
        dev1_props.insert("Trusted".to_string(), OwnedValue::from(true));
        dev1_props.insert(
            "Alias".to_string(),
            OwnedValue::from(zbus::zvariant::Str::from("Keyboard")),
        );
        let mut dev1_ifaces = HashMap::new();
        dev1_ifaces.insert("org.bluez.Device1".to_string(), dev1_props);
        objs.insert(
            OwnedObjectPath::try_from("/org/bluez/hci0/dev_AA_BB").unwrap(),
            dev1_ifaces,
        );

        let mut dev2_props = HashMap::new();
        dev2_props.insert("Paired".to_string(), OwnedValue::from(true));
        dev2_props.insert("Connected".to_string(), OwnedValue::from(true));
        dev2_props.insert("Trusted".to_string(), OwnedValue::from(true));
        dev2_props.insert(
            "Alias".to_string(),
            OwnedValue::from(zbus::zvariant::Str::from("Trackpad")),
        );
        let mut bat_props = HashMap::new();
        bat_props.insert("Percentage".to_string(), OwnedValue::from(85u8));
        let mut dev2_ifaces = HashMap::new();
        dev2_ifaces.insert("org.bluez.Device1".to_string(), dev2_props);
        dev2_ifaces.insert("org.bluez.Battery1".to_string(), bat_props);
        objs.insert(
            OwnedObjectPath::try_from("/org/bluez/hci0/dev_CC_DD").unwrap(),
            dev2_ifaces,
        );

        let snap = parse_managed_objects(&objs);
        assert!(snap.powered);
        assert_eq!(snap.connected_count(), 1);
        assert_eq!(snap.devices.len(), 2);
        // 接続済みの機器が先頭に並ぶこと
        assert_eq!(snap.devices[0].name, "Trackpad");
        assert_eq!(snap.devices[0].battery, Some(85));
        assert_eq!(snap.devices[1].name, "Keyboard");
    }
}
