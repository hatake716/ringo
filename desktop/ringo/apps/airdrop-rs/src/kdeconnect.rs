//! KDE Connect (kdeconnectd) との非同期 D-Bus やり取り。

use crate::core::{sort_devices, validate_direct_host, Device, Payload, PayloadKind};
use gio::prelude::*;
use std::cell::RefCell;
use std::collections::HashMap;
use std::net::{Ipv4Addr, ToSocketAddrs};
use std::rc::Rc;
use std::time::Duration;

pub const BUS_NAME: &str = "org.kde.kdeconnect";
pub const DAEMON_PATH: &str = "/modules/kdeconnect";
pub const DAEMON_IFACE: &str = "org.kde.kdeconnect.daemon";
pub const DEVICE_IFACE: &str = "org.kde.kdeconnect.device";
pub const SHARE_IFACE: &str = "org.kde.kdeconnect.device.share";
pub const BATTERY_IFACE: &str = "org.kde.kdeconnect.device.battery";
pub const PROPERTIES_IFACE: &str = "org.freedesktop.DBus.Properties";
pub const SHARE_PLUGIN: &str = "kdeconnect_share";
pub const CALL_TIMEOUT_MS: i32 = 8000;
pub const DAEMON_MISSING_MESSAGE: &str = "KDE Connect が動いていません";

const SERVICE_MISSING_ERRORS: &[&str] = &[
    "org.freedesktop.DBus.Error.ServiceUnknown",
    "org.freedesktop.DBus.Error.NameHasNoOwner",
    "org.freedesktop.DBus.Error.Spawn.ServiceNotFound",
    "org.freedesktop.DBus.Error.Spawn.ExecFailed",
    "org.freedesktop.DBus.Error.Spawn.ChildExited",
];

pub fn valid_device_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

pub fn device_path(id: &str) -> Result<String, String> {
    if !valid_device_id(id) {
        return Err(format!("端末 ID として使えない文字が含まれています: {id:?}"));
    }
    Ok(format!("{DAEMON_PATH}/devices/{id}"))
}

pub fn describe_error(error: &glib::Error) -> String {
    if let Some(remote) = gio::DBusError::remote_error(error) {
        let name = remote.as_str();
        if SERVICE_MISSING_ERRORS.contains(&name) {
            return DAEMON_MISSING_MESSAGE.to_string();
        }
        if matches!(
            name,
            "org.freedesktop.DBus.Error.UnknownObject"
                | "org.freedesktop.DBus.Error.UnknownMethod"
                | "org.freedesktop.DBus.Error.UnknownInterface"
        ) {
            return "端末の共有機能が使えません (接続が切れたか、共有がオフです)".to_string();
        }
        if matches!(
            name,
            "org.freedesktop.DBus.Error.NoReply" | "org.freedesktop.DBus.Error.Timeout"
        ) {
            return "KDE Connect が応答しません".to_string();
        }
    }
    if error.matches(gio::IOErrorEnum::TimedOut) {
        return "KDE Connect が応答しません".to_string();
    }
    let msg = error.message();
    if let Some(rest) = msg.strip_prefix("GDBus.Error:") {
        if let Some((_, body)) = rest.split_once(':') {
            let trimmed = body.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    if msg.is_empty() {
        "不明なエラー".to_string()
    } else {
        msg.to_string()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonStatus {
    Loading,
    Ready,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonState {
    pub status: DaemonStatus,
    pub devices: Vec<Device>,
    pub message: String,
}

impl DaemonState {
    pub fn loading() -> Self {
        Self {
            status: DaemonStatus::Loading,
            devices: Vec::new(),
            message: String::new(),
        }
    }

    pub fn ready(devices: Vec<Device>) -> Self {
        Self {
            status: DaemonStatus::Ready,
            devices,
            message: String::new(),
        }
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self {
            status: DaemonStatus::Unavailable,
            devices: Vec::new(),
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FakeMode {
    Sample,
    Single,
    None,
    NoDaemon,
}

pub fn fake_mode_from_env(val: Option<&str>) -> Result<Option<FakeMode>, String> {
    let Some(raw) = val else {
        return Ok(None);
    };
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "" | "0" | "no" | "false" => Ok(None),
        "1" | "yes" | "true" | "sample" => Ok(Some(FakeMode::Sample)),
        "single" => Ok(Some(FakeMode::Single)),
        "none" | "empty" => Ok(Some(FakeMode::None)),
        "nodaemon" => Ok(Some(FakeMode::NoDaemon)),
        _ => Err(format!(
            "AIRDROP_FAKE_DEVICES に使えるのは sample, single, none, nodaemon です: {raw:?}"
        )),
    }
}

fn fake_devices(mode: FakeMode) -> Vec<Device> {
    match mode {
        FakeMode::Sample => vec![
            Device {
                id: "fakepixel10a".into(),
                name: "Pixel 10a".into(),
                device_type: "phone".into(),
                reachable: true,
                paired: true,
                pair_requested: false,
                pair_requested_by_peer: false,
                verification_key: String::new(),
                share_enabled: true,
                share_loaded: true,
                battery: Some(80),
                charging: true,
            },
            Device {
                id: "faketablet".into(),
                name: "Galaxy Tab S9".into(),
                device_type: "tablet".into(),
                reachable: true,
                paired: true,
                pair_requested: false,
                pair_requested_by_peer: false,
                verification_key: String::new(),
                share_enabled: true,
                share_loaded: true,
                battery: Some(46),
                charging: false,
            },
            Device {
                id: "fakelivingtv".into(),
                name: "リビングのテレビ".into(),
                device_type: "tv".into(),
                reachable: false,
                paired: true,
                pair_requested: false,
                pair_requested_by_peer: false,
                verification_key: String::new(),
                share_enabled: true,
                share_loaded: false,
                battery: None,
                charging: false,
            },
        ],
        FakeMode::Single => vec![
            Device {
                id: "fakepixel10a".into(),
                name: "Pixel 10a".into(),
                device_type: "phone".into(),
                reachable: true,
                paired: true,
                pair_requested: false,
                pair_requested_by_peer: false,
                verification_key: String::new(),
                share_enabled: true,
                share_loaded: true,
                battery: Some(80),
                charging: true,
            },
            Device {
                id: "fakeoldphone".into(),
                name: "Pixel 6".into(),
                device_type: "phone".into(),
                reachable: false,
                paired: true,
                pair_requested: false,
                pair_requested_by_peer: false,
                verification_key: String::new(),
                share_enabled: true,
                share_loaded: false,
                battery: None,
                charging: false,
            },
        ],
        FakeMode::None | FakeMode::NoDaemon => Vec::new(),
    }
}

struct ProbeAccum {
    generation: u64,
    remaining: usize,
    props: HashMap<String, Option<HashMap<String, glib::Variant>>>,
    share_enabled: HashMap<String, Option<bool>>,
    share_loaded: HashMap<String, Option<bool>>,
    battery: HashMap<String, Option<HashMap<String, glib::Variant>>>,
}

impl ProbeAccum {
    fn build_devices(&self, ids: &[String]) -> Vec<Device> {
        let mut out = Vec::new();
        for id in ids {
            let Some(Some(props)) = self.props.get(id) else {
                continue;
            };
            let paired = props
                .get("isPaired")
                .and_then(|v| v.get::<bool>())
                .unwrap_or(false);
            let reachable = props
                .get("isReachable")
                .and_then(|v| v.get::<bool>())
                .unwrap_or(false);
            if !paired && !reachable {
                continue;
            }
            let pair_requested = props
                .get("isPairRequested")
                .and_then(|v| v.get::<bool>())
                .unwrap_or(false);
            let pair_requested_by_peer = props
                .get("isPairRequestedByPeer")
                .and_then(|v| v.get::<bool>())
                .unwrap_or(false);
            let verification_key = props
                .get("verificationKey")
                .and_then(|v| v.get::<String>())
                .unwrap_or_default();
            let name = props
                .get("name")
                .and_then(|v| v.get::<String>())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| id.chars().take(8).collect());
            let device_type = props
                .get("type")
                .and_then(|v| v.get::<String>())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "phone".into());
            let share_enabled = self
                .share_enabled
                .get(id)
                .and_then(|v| *v)
                .unwrap_or(true);
            let share_loaded = paired
                && reachable
                && self
                    .share_loaded
                    .get(id)
                    .and_then(|v| *v)
                    .unwrap_or(false);
            let mut battery = None;
            let mut charging = false;
            if paired && reachable {
                if let Some(Some(bmap)) = self.battery.get(id) {
                    if let Some(charge) = bmap.get("charge").and_then(|v| v.get::<i32>()) {
                        if (0..=100).contains(&charge) {
                            battery = Some(charge);
                            charging = bmap
                                .get("isCharging")
                                .and_then(|v| v.get::<bool>())
                                .unwrap_or(false);
                        }
                    }
                }
            }
            out.push(Device {
                id: id.clone(),
                name,
                device_type,
                reachable,
                paired,
                pair_requested,
                pair_requested_by_peer,
                verification_key,
                share_enabled,
                share_loaded,
                battery,
                charging,
            });
        }
        sort_devices(out)
    }
}

struct Inner {
    conn: Option<gio::DBusConnection>,
    fake: Option<(FakeMode, Vec<Device>)>,
    state: DaemonState,
    generation: u64,
    starting: bool,
    subscriptions: Vec<gio::SignalSubscriptionId>,
    unwatch_fn: Option<Box<dyn FnOnce()>>,
    refresh_source: Option<glib::SourceId>,
    on_state: Box<dyn Fn(DaemonState)>,
}

#[derive(Clone)]
pub struct KdeConnectClient {
    inner: Rc<RefCell<Inner>>,
}

impl KdeConnectClient {
    pub fn new(on_state: impl Fn(DaemonState) + 'static) -> Self {
        Self {
            inner: Rc::new(RefCell::new(Inner {
                conn: None,
                fake: None,
                state: DaemonState::loading(),
                generation: 0,
                starting: false,
                subscriptions: Vec::new(),
                unwatch_fn: None,
                refresh_source: None,
                on_state: Box::new(on_state),
            })),
        }
    }

    pub fn state(&self) -> DaemonState {
        self.inner.borrow().state.clone()
    }

    pub fn fail(&self, message: impl Into<String>) {
        self.emit(DaemonState::unavailable(message));
    }

    fn emit(&self, state: DaemonState) {
        self.inner.borrow_mut().state = state.clone();
        let cb_state = state;
        // コールバック内で再入する可能性があるため、借用を離してから呼ぶ。
        let inner_ref = Rc::clone(&self.inner);
        glib::idle_add_local_once(move || {
            (inner_ref.borrow().on_state)(cb_state);
        });
    }

    pub fn attach_fake(&self, mode: FakeMode) {
        {
            let mut inner = self.inner.borrow_mut();
            inner.fake = Some((mode, fake_devices(mode)));
        }
        self.refresh(true);
    }

    pub fn attach(&self, conn: gio::DBusConnection) {
        let client_sub1 = self.clone();
        let sub1 = conn.signal_subscribe(
            Some(BUS_NAME),
            Some(DAEMON_IFACE),
            None,
            Some(DAEMON_PATH),
            None,
            gio::DBusSignalFlags::NONE,
            move |_, _, _, _, _, _| client_sub1.schedule_refresh(),
        );
        let client_sub2 = self.clone();
        let sub2 = conn.signal_subscribe(
            Some(BUS_NAME),
            Some(DEVICE_IFACE),
            None,
            None,
            None,
            gio::DBusSignalFlags::NONE,
            move |_, _, _, _, _, _| client_sub2.schedule_refresh(),
        );
        let client_sub3 = self.clone();
        let sub3 = conn.signal_subscribe(
            Some(BUS_NAME),
            Some(BATTERY_IFACE),
            None,
            None,
            None,
            gio::DBusSignalFlags::NONE,
            move |_, _, _, _, _, _| client_sub3.schedule_refresh(),
        );

        let client_app = self.clone();
        let client_van = self.clone();
        let watcher = gio::bus_watch_name_on_connection(
            &conn,
            BUS_NAME,
            gio::BusNameWatcherFlags::NONE,
            move |_, _, _| {
                if !client_app.inner.borrow().starting {
                    client_app.schedule_refresh();
                }
            },
            move |_, _| {
                let mut inner = client_van.inner.borrow_mut();
                if inner.starting {
                    return;
                }
                inner.generation += 1;
                drop(inner);
                client_van.emit(DaemonState::unavailable(DAEMON_MISSING_MESSAGE));
            },
        );

        {
            let mut inner = self.inner.borrow_mut();
            inner.conn = Some(conn);
            inner.subscriptions = vec![sub1, sub2, sub3];
            inner.unwatch_fn = Some(Box::new(move || gio::bus_unwatch_name(watcher)));
            inner.starting = true;
        }
        self.refresh(true);
    }

    pub fn stop(&self) {
        let mut inner = self.inner.borrow_mut();
        if let Some(src) = inner.refresh_source.take() {
            src.remove();
        }
        if let Some(conn) = inner.conn.take() {
            for sub in inner.subscriptions.drain(..) {
                conn.signal_unsubscribe(sub);
            }
        }
        if let Some(unwatch) = inner.unwatch_fn.take() {
            unwatch();
        }
        inner.generation += 1;
    }

    pub fn schedule_refresh(&self) {
        let mut inner = self.inner.borrow_mut();
        if inner.refresh_source.is_some() {
            return;
        }
        let client = self.clone();
        let src = glib::timeout_add_local_once(Duration::from_millis(150), move || {
            client.inner.borrow_mut().refresh_source = None;
            client.refresh(false);
        });
        inner.refresh_source = Some(src);
    }

    pub fn refresh(&self, autostart: bool) {
        if let Some((mode, devs)) = self.inner.borrow().fake.clone() {
            if mode == FakeMode::NoDaemon {
                self.emit(DaemonState::unavailable(DAEMON_MISSING_MESSAGE));
            } else {
                self.emit(DaemonState::ready(sort_devices(devs)));
            }
            return;
        }

        let (conn, generation) = {
            let mut inner = self.inner.borrow_mut();
            let Some(conn) = inner.conn.clone() else {
                return;
            };
            inner.generation += 1;
            (conn, inner.generation)
        };

        let flags = if autostart {
            gio::DBusCallFlags::NONE
        } else {
            gio::DBusCallFlags::NO_AUTO_START
        };

        let client = self.clone();
        conn.call(
            Some(BUS_NAME),
            DAEMON_PATH,
            DAEMON_IFACE,
            "devices",
            Some(&(false, false).to_variant()),
            Some(glib::VariantTy::new("(as)").unwrap()),
            flags,
            CALL_TIMEOUT_MS,
            gio::Cancellable::NONE,
            move |res| {
                client.on_devices_listed(generation, res);
            },
        );
    }

    fn on_devices_listed(&self, generation: u64, res: Result<glib::Variant, glib::Error>) {
        let conn = {
            let mut inner = self.inner.borrow_mut();
            if generation != inner.generation {
                return;
            }
            inner.starting = false;
            inner.conn.clone()
        };

        let variant = match res {
            Ok(v) => v,
            Err(err) => {
                self.emit(DaemonState::unavailable(describe_error(&err)));
                return;
            }
        };

        let Some((raw_ids,)) = variant.get::<(Vec<String>,)>() else {
            self.emit(DaemonState::ready(Vec::new()));
            return;
        };
        let ids: Vec<String> = raw_ids.into_iter().filter(|id| valid_device_id(id)).collect();
        if ids.is_empty() {
            self.emit(DaemonState::ready(Vec::new()));
            return;
        }
        let Some(conn) = conn else {
            return;
        };

        let accum = Rc::new(RefCell::new(ProbeAccum {
            generation,
            remaining: ids.len() * 4,
            props: HashMap::new(),
            share_enabled: HashMap::new(),
            share_loaded: HashMap::new(),
            battery: HashMap::new(),
        }));
        let ids_rc = Rc::new(ids);

        for id in ids_rc.iter() {
            let Ok(path) = device_path(id) else {
                continue;
            };

            // 1. properties
            {
                let client = self.clone();
                let accum = Rc::clone(&accum);
                let ids_rc = Rc::clone(&ids_rc);
                let id_c = id.clone();
                conn.call(
                    Some(BUS_NAME),
                    &path,
                    PROPERTIES_IFACE,
                    "GetAll",
                    Some(&(DEVICE_IFACE,).to_variant()),
                    Some(glib::VariantTy::new("(a{sv})").unwrap()),
                    gio::DBusCallFlags::NO_AUTO_START,
                    CALL_TIMEOUT_MS,
                    gio::Cancellable::NONE,
                    move |res| {
                        let val = res.ok().and_then(|v| v.get::<(HashMap<String, glib::Variant>,)>().map(|t| t.0));
                        Self::finish_probe(&client, &accum, &ids_rc, |a| {
                            a.props.insert(id_c, val);
                        });
                    },
                );
            }

            // 2. share_enabled
            {
                let client = self.clone();
                let accum = Rc::clone(&accum);
                let ids_rc = Rc::clone(&ids_rc);
                let id_c = id.clone();
                conn.call(
                    Some(BUS_NAME),
                    &path,
                    DEVICE_IFACE,
                    "isPluginEnabled",
                    Some(&(SHARE_PLUGIN,).to_variant()),
                    Some(glib::VariantTy::new("(b)").unwrap()),
                    gio::DBusCallFlags::NO_AUTO_START,
                    CALL_TIMEOUT_MS,
                    gio::Cancellable::NONE,
                    move |res| {
                        let val = res.ok().and_then(|v| v.get::<(bool,)>().map(|t| t.0));
                        Self::finish_probe(&client, &accum, &ids_rc, |a| {
                            a.share_enabled.insert(id_c, val);
                        });
                    },
                );
            }

            // 3. share_loaded
            {
                let client = self.clone();
                let accum = Rc::clone(&accum);
                let ids_rc = Rc::clone(&ids_rc);
                let id_c = id.clone();
                conn.call(
                    Some(BUS_NAME),
                    &path,
                    DEVICE_IFACE,
                    "hasPlugin",
                    Some(&(SHARE_PLUGIN,).to_variant()),
                    Some(glib::VariantTy::new("(b)").unwrap()),
                    gio::DBusCallFlags::NO_AUTO_START,
                    CALL_TIMEOUT_MS,
                    gio::Cancellable::NONE,
                    move |res| {
                        let val = res.ok().and_then(|v| v.get::<(bool,)>().map(|t| t.0));
                        Self::finish_probe(&client, &accum, &ids_rc, |a| {
                            a.share_loaded.insert(id_c, val);
                        });
                    },
                );
            }

            // 4. battery
            {
                let client = self.clone();
                let accum = Rc::clone(&accum);
                let ids_rc = Rc::clone(&ids_rc);
                let id_c = id.clone();
                let bat_path = format!("{path}/battery");
                conn.call(
                    Some(BUS_NAME),
                    &bat_path,
                    PROPERTIES_IFACE,
                    "GetAll",
                    Some(&(BATTERY_IFACE,).to_variant()),
                    Some(glib::VariantTy::new("(a{sv})").unwrap()),
                    gio::DBusCallFlags::NO_AUTO_START,
                    CALL_TIMEOUT_MS,
                    gio::Cancellable::NONE,
                    move |res| {
                        let val = res.ok().and_then(|v| v.get::<(HashMap<String, glib::Variant>,)>().map(|t| t.0));
                        Self::finish_probe(&client, &accum, &ids_rc, |a| {
                            a.battery.insert(id_c, val);
                        });
                    },
                );
            }
        }
    }

    fn finish_probe(
        client: &KdeConnectClient,
        accum: &Rc<RefCell<ProbeAccum>>,
        ids: &Rc<Vec<String>>,
        update: impl FnOnce(&mut ProbeAccum),
    ) {
        let mut a = accum.borrow_mut();
        if a.generation != client.inner.borrow().generation {
            return;
        }
        update(&mut a);
        a.remaining = a.remaining.saturating_sub(1);
        if a.remaining == 0 {
            let devices = a.build_devices(ids);
            drop(a);
            client.emit(DaemonState::ready(devices));
        }
    }

    pub fn share(&self, device_id: &str, payload: &Payload, done: impl FnOnce(bool, String) + 'static) {
        if self.inner.borrow().fake.is_some() {
            eprintln!("AIRDROP_FAKE_DEVICES: {device_id} へ送信したことにします");
            done(true, String::new());
            return;
        }
        let Some(conn) = self.inner.borrow().conn.clone() else {
            done(false, "KDE Connect に繋がっていません".into());
            return;
        };
        let Ok(base) = device_path(device_id) else {
            done(false, "端末 ID が不正です".into());
            return;
        };
        let path = format!("{base}/share");
        let (method, params) = match payload.kind {
            PayloadKind::Files => {
                if payload.uris.is_empty() {
                    done(false, "送るものがありません".into());
                    return;
                }
                ("shareUrls", (payload.uris.clone(),).to_variant())
            }
            PayloadKind::Link => ("shareUrl", (payload.text.clone(),).to_variant()),
            PayloadKind::Text => ("shareText", (payload.text.clone(),).to_variant()),
        };

        let done_cell = RefCell::new(Some(done));
        conn.call(
            Some(BUS_NAME),
            &path,
            SHARE_IFACE,
            method,
            Some(&params),
            None,
            gio::DBusCallFlags::NO_AUTO_START,
            CALL_TIMEOUT_MS,
            gio::Cancellable::NONE,
            move |res| {
                if let Some(cb) = done_cell.borrow_mut().take() {
                    match res {
                        Ok(_) => cb(true, String::new()),
                        Err(err) => cb(false, describe_error(&err)),
                    }
                }
            },
        );
    }

    pub fn set_share_enabled(
        &self,
        device_ids: Vec<String>,
        enabled: bool,
        done: impl FnOnce(bool, String) + 'static,
    ) {
        if let Some((_, devs)) = self.inner.borrow_mut().fake.as_mut() {
            for d in devs.iter_mut() {
                if device_ids.contains(&d.id) {
                    d.share_enabled = enabled;
                    d.share_loaded = d.reachable && enabled;
                }
            }
            self.refresh(false);
            done(true, String::new());
            return;
        }

        let Some(conn) = self.inner.borrow().conn.clone() else {
            done(false, "KDE Connect に繋がっていません".into());
            return;
        };
        let valid_ids: Vec<String> = device_ids
            .into_iter()
            .filter(|id| valid_device_id(id))
            .collect();
        if valid_ids.is_empty() {
            done(true, String::new());
            return;
        }

        let remaining = Rc::new(RefCell::new(valid_ids.len()));
        let first_error: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
        let done_rc: Rc<RefCell<Option<Box<dyn FnOnce(bool, String)>>>> =
            Rc::new(RefCell::new(Some(Box::new(done))));

        for id in valid_ids {
            let Ok(path) = device_path(&id) else {
                continue;
            };
            let rem = Rc::clone(&remaining);
            let ferr = Rc::clone(&first_error);
            let done_c = Rc::clone(&done_rc);
            let client = self.clone();
            conn.call(
                Some(BUS_NAME),
                &path,
                DEVICE_IFACE,
                "setPluginEnabled",
                Some(&(SHARE_PLUGIN, enabled).to_variant()),
                None,
                gio::DBusCallFlags::NO_AUTO_START,
                CALL_TIMEOUT_MS,
                gio::Cancellable::NONE,
                move |res| {
                    if let Err(err) = res {
                        let mut g = ferr.borrow_mut();
                        if g.is_none() {
                            *g = Some(describe_error(&err));
                        }
                    }
                    let mut r = rem.borrow_mut();
                    *r = r.saturating_sub(1);
                    if *r == 0 {
                        client.schedule_refresh();
                        if let Some(cb) = done_c.borrow_mut().take() {
                            let err = ferr.borrow_mut().take();
                            cb(err.is_none(), err.unwrap_or_default());
                        }
                    }
                },
            );
        }
    }

    pub fn pair_device(
        &self,
        device_id: &str,
        accept_incoming: bool,
        done: impl FnOnce(bool, String) + 'static,
    ) {
        if let Some((_, devs)) = self.inner.borrow_mut().fake.as_mut() {
            for d in devs.iter_mut() {
                if d.id == device_id {
                    d.paired = true;
                    d.pair_requested = false;
                    d.pair_requested_by_peer = false;
                }
            }
            self.refresh(false);
            done(true, String::new());
            return;
        }
        let Some(conn) = self.inner.borrow().conn.clone() else {
            done(false, "KDE Connect に繋がっていません".into());
            return;
        };
        let Ok(path) = device_path(device_id) else {
            done(false, "端末 ID が不正です".into());
            return;
        };
        let method = if accept_incoming {
            "acceptPairing"
        } else {
            "requestPairing"
        };
        let done_cell = RefCell::new(Some(done));
        let client = self.clone();
        conn.call(
            Some(BUS_NAME),
            &path,
            DEVICE_IFACE,
            method,
            None,
            None,
            gio::DBusCallFlags::NO_AUTO_START,
            CALL_TIMEOUT_MS,
            gio::Cancellable::NONE,
            move |res| {
                client.schedule_refresh();
                if let Some(cb) = done_cell.borrow_mut().take() {
                    match res {
                        Ok(_) => cb(true, String::new()),
                        Err(err) => cb(false, describe_error(&err)),
                    }
                }
            },
        );
    }

    pub fn add_custom_device(&self, host: &str, done: impl FnOnce(bool, String) + 'static) {
        let normalized = match validate_direct_host(host) {
            Ok(h) => h,
            Err(e) => {
                done(false, e);
                return;
            }
        };
        let Some(conn) = self.inner.borrow().conn.clone() else {
            done(false, "デーモンに接続できません。".into());
            return;
        };

        let client = self.clone();
        let done_rc: Rc<RefCell<Option<Box<dyn FnOnce(bool, String)>>>> =
            Rc::new(RefCell::new(Some(Box::new(done))));

        // IPv4 解決（バックグラウンドスレッドでブロッキング DNS 解決）
        let (tx, rx) = std::sync::mpsc::channel::<Result<String, String>>();
        std::thread::spawn(move || {
            let res = if let Ok(ip) = normalized.parse::<Ipv4Addr>() {
                Ok(ip.to_string())
            } else {
                match (normalized.as_str(), 0u16).to_socket_addrs() {
                    Ok(addrs) => addrs
                        .filter_map(|sa| match sa {
                            std::net::SocketAddr::V4(v4) => Some(v4.ip().to_string()),
                            std::net::SocketAddr::V6(_) => None,
                        })
                        .next()
                        .ok_or_else(|| "IPv4 アドレスが見つかりません。".to_string()),
                    Err(e) => Err(e.to_string()),
                }
            };
            let _ = tx.send(res);
        });

        glib::timeout_add_local(Duration::from_millis(20), move || {
            match rx.try_recv() {
                Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(_) => {
                    if let Some(cb) = done_rc.borrow_mut().take() {
                        cb(false, "接続先の解決に失敗しました。".into());
                    }
                    glib::ControlFlow::Break
                }
                Ok(Err(err)) => {
                    if let Some(cb) = done_rc.borrow_mut().take() {
                        cb(false, err);
                    }
                    glib::ControlFlow::Break
                }
                Ok(Ok(numeric_ip)) => {
                    Self::apply_custom_device(&client, &conn, numeric_ip, Rc::clone(&done_rc));
                    glib::ControlFlow::Break
                }
            }
        });
    }

    fn apply_custom_device(
        client: &KdeConnectClient,
        conn: &gio::DBusConnection,
        numeric_ip: String,
        done_rc: Rc<RefCell<Option<Box<dyn FnOnce(bool, String)>>>>,
    ) {
        let client_c = client.clone();
        let conn_c = conn.clone();
        conn.call(
            Some(BUS_NAME),
            DAEMON_PATH,
            PROPERTIES_IFACE,
            "Get",
            Some(&(DAEMON_IFACE, "customDevices").to_variant()),
            Some(glib::VariantTy::new("(v)").unwrap()),
            gio::DBusCallFlags::NONE,
            CALL_TIMEOUT_MS,
            gio::Cancellable::NONE,
            move |res| {
                let variant = match res {
                    Ok(v) => v,
                    Err(err) => {
                        if let Some(cb) = done_rc.borrow_mut().take() {
                            cb(false, describe_error(&err));
                        }
                        return;
                    }
                };
                let Some((inner_v,)) = variant.get::<(glib::Variant,)>() else {
                    if let Some(cb) = done_rc.borrow_mut().take() {
                        cb(false, "customDevices の形式が不正です。".into());
                    }
                    return;
                };
                let Some(mut hosts) = inner_v.get::<Vec<String>>() else {
                    if let Some(cb) = done_rc.borrow_mut().take() {
                        cb(false, "customDevices の形式が不正です。".into());
                    }
                    return;
                };
                if hosts.contains(&numeric_ip) {
                    Self::force_network_change(&client_c, &conn_c, done_rc);
                    return;
                }
                hosts.push(numeric_ip);
                let client_s = client_c.clone();
                let conn_s = conn_c.clone();
                let done_s = Rc::clone(&done_rc);
                conn_c.call(
                    Some(BUS_NAME),
                    DAEMON_PATH,
                    PROPERTIES_IFACE,
                    "Set",
                    Some(&(DAEMON_IFACE, "customDevices", hosts.to_variant()).to_variant()),
                    None,
                    gio::DBusCallFlags::NONE,
                    CALL_TIMEOUT_MS,
                    gio::Cancellable::NONE,
                    move |res| {
                        if let Err(err) = res {
                            if let Some(cb) = done_s.borrow_mut().take() {
                                cb(false, describe_error(&err));
                            }
                            return;
                        }
                        Self::force_network_change(&client_s, &conn_s, done_s);
                    },
                );
            },
        );
    }

    fn force_network_change(
        client: &KdeConnectClient,
        conn: &gio::DBusConnection,
        done_rc: Rc<RefCell<Option<Box<dyn FnOnce(bool, String)>>>>,
    ) {
        let client_c = client.clone();
        conn.call(
            Some(BUS_NAME),
            DAEMON_PATH,
            DAEMON_IFACE,
            "forceOnNetworkChange",
            None,
            None,
            gio::DBusCallFlags::NONE,
            CALL_TIMEOUT_MS,
            gio::Cancellable::NONE,
            move |res| {
                if let Some(cb) = done_rc.borrow_mut().take() {
                    match res {
                        Ok(_) => {
                            client_c.refresh(true);
                            cb(
                                true,
                                "接続先を追加しました。初回は KDE Connect の設定でペア設定してください。".into(),
                            );
                        }
                        Err(err) => cb(false, describe_error(&err)),
                    }
                }
            },
        );
    }
}
