use crate::avahi::spawn_avahi_discovery;
use crate::clipboard_bridge::{set_clipboard_text, spawn_clipboard_watcher, EchoGuard};
use crate::config::{KdeConnectConfig, TrustedDeviceEntry};
use crate::crypto::{load_or_generate_identity, parse_x509_info, verification_key, DeviceIdentity};
use crate::dbus_api;
use crate::desktop_notify::{DesktopNotifier, NotifyCallback};
use crate::lan::{DeviceLinkHandle, LanContext, LanEvent, LanSettings, PeerPolicySnapshot};
use crate::packet::{
    device_icon_for_status, filter_device_name, is_valid_device_id, now_millis, now_secs,
    NetworkPacket, ALL_PLUGINS, PACKET_TYPE_BATTERY, PACKET_TYPE_CLIPBOARD,
    PACKET_TYPE_CLIPBOARD_CONNECT, PACKET_TYPE_CONNECTIVITY_REPORT,
    PACKET_TYPE_FINDMYPHONE_REQUEST, PACKET_TYPE_MPRIS, PACKET_TYPE_NOTIFICATION,
    PACKET_TYPE_PAIR, PACKET_TYPE_PING, PACKET_TYPE_SFTP, PACKET_TYPE_SHARE_REQUEST,
    PACKET_TYPE_TELEPHONY,
};
use crate::plugins::{
    album_art_cached_url, build_clipboard_packet, build_findmyphone_packet,
    build_mpris_action_packet, build_mpris_position_packet, build_mpris_request_album_art,
    build_mpris_request_player_list, build_mpris_request_player_status, build_mpris_seek_packet,
    build_mpris_volume_packet, build_notification_action, build_notification_dismiss,
    build_notification_reply, build_notifications_request_all, build_ping_packet,
    build_sftp_browse_request, build_share_upload_item, current_clipboard_to_send,
    extract_auth_code, fetch_and_cache_album_art, fetch_and_cache_notification_icon,
    format_conversation_text, handle_incoming_share, parse_battery_packet,
    parse_connectivity_packet, run_share_uploader, sftp_mount_dir,
    show_phone_desktop_notification, spawn_sftp_mount, unmount_sftp_locked, BatteryState,
    ConnectivityState, MprisPlayerState, MprisState, PhoneNotification, SftpState, ShareUploadItem,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::sync::{mpsc, Mutex};
use url::Url;

const PAIRING_TIMEOUT_SECS: u64 = 30;
const V8_TIMESTAMP_SKEW_SECS: i64 = 1800;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairState {
    NotPaired = 0,
    Requested = 1,
    RequestedByPeer = 2,
    Paired = 3,
}

pub struct DeviceRuntime {
    pub id: String,
    pub name: String,
    pub device_type: String,
    pub protocol_version: i32,
    pub cert_der: Vec<u8>,
    pub spki_der: Vec<u8>,
    pub trusted: bool,
    pub pair_state: PairState,
    pub pair_generation: u64,
    pub pairing_timestamp: Option<i64>,
    pub pending_pair_nid: Option<u32>,
    pub active_links: Vec<DeviceLinkHandle>,
    pub battery: BatteryState,
    pub connectivity: ConnectivityState,
    pub mpris: MprisState,
    pub requested_album_art: HashSet<String>,
    pub notifications: BTreeMap<String, PhoneNotification>,
    pub sftp: Arc<Mutex<SftpState>>,
    pub share_tx: Option<mpsc::UnboundedSender<ShareUploadItem>>,
    pub share_link_id: Option<u64>,
    pub last_clipboard_ts_ms: i64,
}

impl DeviceRuntime {
    pub fn is_reachable(&self) -> bool {
        !self.active_links.is_empty()
    }

    pub fn primary_link(&self) -> Option<&DeviceLinkHandle> {
        self.active_links.last()
    }

    pub fn verification_key_with(&self, self_spki: &[u8]) -> String {
        if self.spki_der.is_empty() {
            return String::new();
        }
        verification_key(self_spki, &self.spki_der, self.pairing_timestamp)
    }

    pub fn status_icon_name(&self) -> String {
        device_icon_for_status(&self.device_type, self.is_reachable(), self.trusted)
    }
}

pub struct MutableState {
    pub config: KdeConnectConfig,
    pub device_type: String,
    pub devices: BTreeMap<String, DeviceRuntime>,
    pub next_notification_seq: u64,
    pub dbus_registered_devices: HashSet<String>,
}

pub struct DaemonCore {
    pub identity: Arc<DeviceIdentity>,
    pub conn: zbus::Connection,
    pub notifier: DesktopNotifier,
    pub lan: LanContext,
    pub echo_guard: Arc<Mutex<EchoGuard>>,
    pub state: RwLock<MutableState>,
}

#[derive(Clone)]
pub struct AppState {
    pub inner: Arc<DaemonCore>,
}

impl AppState {
    pub async fn start(
        conn: zbus::Connection,
        config_dir: Option<PathBuf>,
        settings: LanSettings,
    ) -> Result<Self, String> {
        let base_dir = config_dir.unwrap_or_else(KdeConnectConfig::default_base_dir);
        let config = KdeConnectConfig::load(base_dir);
        let (identity, _) =
            load_or_generate_identity(&config.private_key_path(), &config.certificate_path())?;
        let identity = Arc::new(identity);
        let device_type = detect_local_device_type();

        let policy = Arc::new(RwLock::new(PeerPolicySnapshot {
            announced_name: config.announced_name.clone(),
            device_type: device_type.clone(),
            custom_devices: config.custom_devices.clone(),
            trusted: config.trusted.clone(),
        }));

        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let lan = LanContext::start(Arc::clone(&identity), settings, policy, events_tx).await?;

        let mut devices = BTreeMap::new();
        for (id, entry) in &config.trusted {
            let spki_der = parse_x509_info(&entry.certificate_der)
                .map(|i| i.spki_der)
                .unwrap_or_default();
            devices.insert(
                id.clone(),
                DeviceRuntime {
                    id: id.clone(),
                    name: entry.name.clone(),
                    device_type: entry.device_type.clone(),
                    protocol_version: entry.protocol_version,
                    cert_der: entry.certificate_der.clone(),
                    spki_der,
                    trusted: true,
                    pair_state: PairState::Paired,
                    pair_generation: 0,
                    pairing_timestamp: None,
                    pending_pair_nid: None,
                    active_links: Vec::new(),
                    battery: BatteryState::default(),
                    connectivity: ConnectivityState::default(),
                    mpris: MprisState::default(),
                    requested_album_art: HashSet::new(),
                    notifications: BTreeMap::new(),
                    sftp: Arc::new(Mutex::new(SftpState {
                        mount_point: sftp_mount_dir(id),
                        ..SftpState::default()
                    })),
                    share_tx: None,
                    share_link_id: None,
                    last_clipboard_ts_ms: 0,
                },
            );
        }

        let notifier = DesktopNotifier::new(conn.clone());
        let echo_guard = Arc::new(Mutex::new(EchoGuard::default()));
        let app = Self {
            inner: Arc::new(DaemonCore {
                identity: Arc::clone(&identity),
                conn: conn.clone(),
                notifier: notifier.clone(),
                lan: lan.clone(),
                echo_guard: Arc::clone(&echo_guard),
                state: RwLock::new(MutableState {
                    config,
                    device_type,
                    devices,
                    next_notification_seq: 1,
                    dbus_registered_devices: HashSet::new(),
                }),
            }),
        };

        dbus_api::register_daemon(&app).await?;
        let initial_ids: Vec<String> = {
            let st = app.inner.state.read().unwrap();
            st.devices.keys().cloned().collect()
        };
        for id in initial_ids {
            app.ensure_device_registered_dbus(&id).await;
        }

        app.spawn_notification_action_handler();
        app.spawn_clipboard_broadcast_task();
        if !lan.settings.loopback_mode
            && std::env::var_os("KDECONNECT_DISABLE_AVAHI").is_none()
        {
            let (avahi_tx, mut avahi_rx) = mpsc::unbounded_channel::<String>();
            let announced = {
                let st = app.inner.state.read().unwrap();
                (st.config.announced_name.clone(), st.device_type.clone())
            };
            spawn_avahi_discovery(
                identity.device_id.clone(),
                announced.0,
                announced.1,
                lan.tcp_port,
                avahi_tx,
            );
            let lan_avahi = lan.clone();
            tokio::spawn(async move {
                while let Some(ip_str) = avahi_rx.recv().await {
                    if let Ok(ip) = ip_str.parse::<IpAddr>() {
                        lan_avahi.send_udp_identity_to(&[ip]).await;
                    }
                }
            });
        }

        app.spawn_event_loop(events_rx);
        Ok(app)
    }

    pub async fn shutdown(&self) {
        let sftps: Vec<Arc<Mutex<SftpState>>> = {
            let st = self.inner.state.read().unwrap();
            st.devices.values().map(|d| Arc::clone(&d.sftp)).collect()
        };
        for sftp in sftps {
            unmount_sftp_locked(&sftp).await;
        }
    }

    pub fn sync_policy(&self) {
        let st = self.inner.state.read().unwrap();
        let mut pol = self.inner.lan.policy.write().unwrap();
        pol.announced_name = st.config.announced_name.clone();
        pol.device_type = st.device_type.clone();
        pol.custom_devices = st.config.custom_devices.clone();
        pol.trusted = st.config.trusted.clone();
    }

    pub async fn ensure_device_registered_dbus(&self, id: &str) {
        let should_reg = {
            let mut st = self.inner.state.write().unwrap();
            st.devices.contains_key(id) && st.dbus_registered_devices.insert(id.to_string())
        };
        if should_reg {
            let _ = dbus_api::register_device(self, id).await;
        }
    }

    fn spawn_event_loop(&self, mut rx: mpsc::UnboundedReceiver<LanEvent>) {
        let app = self.clone();
        tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                match ev {
                    LanEvent::LinkConnected {
                        device_id,
                        name,
                        device_type,
                        protocol_version,
                        cert_der,
                        peer_ip,
                        link,
                    } => {
                        app.on_link_connected(
                            device_id,
                            name,
                            device_type,
                            protocol_version,
                            cert_der,
                            peer_ip,
                            link,
                        )
                        .await;
                    }
                    LanEvent::PacketReceived {
                        device_id,
                        link_id,
                        packet,
                    } => {
                        app.on_packet_received(&device_id, link_id, packet).await;
                    }
                    LanEvent::LinkDisconnected { device_id, link_id } => {
                        app.on_link_disconnected(&device_id, link_id).await;
                    }
                }
            }
        });
    }

    fn spawn_notification_action_handler(&self) {
        let app = self.clone();
        self.inner.notifier.spawn_listener(move |meta, action_key| {
            let app_c = app.clone();
            tokio::spawn(async move {
                match meta {
                    NotifyCallback::Pairing { device_id } => {
                        if action_key == "accept" {
                            let _ = app_c.accept_pairing(&device_id).await;
                        } else if action_key == "reject" {
                            let _ = app_c.cancel_pairing(&device_id).await;
                        }
                    }
                    NotifyCallback::PhoneNotification {
                        device_id,
                        internal_id,
                    } => {
                        if let Some(code) = extract_auth_code(&action_key) {
                            let _ = set_clipboard_text(
                                &app_c.inner.conn,
                                &app_c.inner.echo_guard,
                                &code,
                            )
                            .await;
                            return;
                        }
                        let pkt_opt = {
                            let st = app_c.inner.state.read().unwrap();
                            st.devices.get(&device_id).and_then(|d| {
                                if d.trusted
                                    && st.config.is_plugin_enabled(&device_id, "kdeconnect_notifications")
                                {
                                    d.primary_link().map(|_| {
                                        build_notification_action(&internal_id, &action_key)
                                    })
                                } else {
                                    None
                                }
                            })
                        };
                        if let Some(pkt) = pkt_opt {
                            app_c.send_device_packet(&device_id, pkt);
                        }
                    }
                }
            });
        });
    }

    fn spawn_clipboard_broadcast_task(&self) {
        let (clip_tx, mut clip_rx) = mpsc::unbounded_channel::<String>();
        spawn_clipboard_watcher(
            self.inner.conn.clone(),
            Arc::clone(&self.inner.echo_guard),
            clip_tx,
        );
        let app = self.clone();
        tokio::spawn(async move {
            while let Some(text) = clip_rx.recv().await {
                let targets: Vec<String> = {
                    let st = app.inner.state.read().unwrap();
                    st.devices
                        .values()
                        .filter(|d| {
                            d.trusted
                                && d.is_reachable()
                                && st.config.is_plugin_enabled(&d.id, "kdeconnect_clipboard")
                        })
                        .map(|d| d.id.clone())
                        .collect()
                };
                for id in targets {
                    app.send_device_packet(&id, build_clipboard_packet(&text));
                }
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    async fn on_link_connected(
        &self,
        device_id: String,
        name: String,
        device_type: String,
        protocol_version: i32,
        cert_der: Vec<u8>,
        peer_ip: IpAddr,
        link: DeviceLinkHandle,
    ) {
        if !is_valid_device_id(&device_id) {
            link.close();
            return;
        }
        let spki_der = parse_x509_info(&cert_der)
            .map(|i| i.spki_der)
            .unwrap_or_default();

        let (share_rx, link_clone, dev_name, pinned_opt);
        let (added, became_reachable, name_changed, type_changed, is_trusted);

        {
            let mut st = self.inner.state.write().unwrap();
            let existed = st.devices.contains_key(&device_id);
            added = !existed;

            let (tx, rx) = mpsc::unbounded_channel();
            share_rx = rx;
            link_clone = link.clone();

            if !existed {
                let mut dev = DeviceRuntime {
                    id: device_id.clone(),
                    name: filter_device_name(&name),
                    device_type: device_type.clone(),
                    protocol_version,
                    cert_der: cert_der.clone(),
                    spki_der,
                    trusted: false,
                    pair_state: PairState::NotPaired,
                    pair_generation: 0,
                    pairing_timestamp: None,
                    pending_pair_nid: None,
                    active_links: vec![link],
                    battery: BatteryState::default(),
                    connectivity: ConnectivityState::default(),
                    mpris: MprisState::default(),
                    requested_album_art: HashSet::new(),
                    notifications: BTreeMap::new(),
                    sftp: Arc::new(Mutex::new(SftpState {
                        mount_point: sftp_mount_dir(&device_id),
                        ..SftpState::default()
                    })),
                    share_tx: Some(tx),
                    share_link_id: Some(link_clone.link_id),
                    last_clipboard_ts_ms: 0,
                };
                dev.share_link_id = Some(link_clone.link_id);
                dev_name = dev.name.clone();
                pinned_opt = Some(cert_der.clone());
                became_reachable = true;
                name_changed = false;
                type_changed = false;
                is_trusted = false;
                st.devices.insert(device_id.clone(), dev);
            } else {
                let (saved_name, saved_type, trusted_update) = {
                    let dev = st.devices.get_mut(&device_id).unwrap();
                    became_reachable = dev.active_links.is_empty();
                    let clean_name = filter_device_name(&name);
                    name_changed = dev.name != clean_name;
                    type_changed = dev.device_type != device_type;
                    if name_changed {
                        dev.name = clean_name;
                    }
                    if type_changed {
                        dev.device_type = device_type.clone();
                    }
                    dev.protocol_version = protocol_version;
                    if !dev.trusted {
                        dev.cert_der = cert_der.clone();
                        dev.spki_der = spki_der;
                    }
                    dev.active_links.push(link);
                    dev.share_tx = Some(tx);
                    dev.share_link_id = Some(link_clone.link_id);
                    dev_name = dev.name.clone();
                    pinned_opt = Some(dev.cert_der.clone()).filter(|c| !c.is_empty());
                    is_trusted = dev.trusted;
                    (
                        dev.name.clone(),
                        dev.device_type.clone(),
                        dev.trusted && (name_changed || type_changed),
                    )
                };
                if trusted_update {
                    if let Some(entry) = st.config.trusted.get_mut(&device_id) {
                        entry.name = saved_name;
                        entry.device_type = saved_type;
                        entry.protocol_version = protocol_version;
                        st.config.save_trusted();
                    }
                }
            }
        }

        if name_changed || type_changed {
            self.sync_policy();
        }

        // Spawn share uploader bound to the newest link.
        let bind_addr = if matches!(peer_ip, IpAddr::V4(v4) if v4.is_loopback())
            || self.inner.lan.settings.loopback_mode
        {
            IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
        } else {
            IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED)
        };
        tokio::spawn(run_share_uploader(
            share_rx,
            device_id.clone(),
            dev_name.clone(),
            Arc::clone(&self.inner.identity),
            pinned_opt,
            link_clone,
            bind_addr,
            self.inner.notifier.clone(),
        ));

        self.ensure_device_registered_dbus(&device_id).await;
        if added {
            dbus_api::emit_daemon_device_added(self, &device_id).await;
        }
        if name_changed {
            dbus_api::emit_device_name_changed(self, &device_id, &dev_name).await;
        }
        if type_changed {
            dbus_api::emit_device_type_changed(self, &device_id, &device_type).await;
        }
        if became_reachable {
            dbus_api::emit_device_reachable(self, &device_id, true).await;
            dbus_api::emit_daemon_device_visibility(self, &device_id, true).await;
            if is_trusted {
                dbus_api::emit_device_plugins_changed(self, &device_id).await;
                self.send_initial_plugin_sync(&device_id);
            }
        }
    }

    fn send_initial_plugin_sync(&self, device_id: &str) {
        let (noti_en, mpris_en) = {
            let st = self.inner.state.read().unwrap();
            (
                st.config.is_plugin_enabled(device_id, "kdeconnect_notifications"),
                st.config.is_plugin_enabled(device_id, "kdeconnect_mprisremote"),
            )
        };
        if noti_en {
            self.send_device_packet(device_id, build_notifications_request_all());
        }
        if mpris_en {
            self.send_device_packet(device_id, build_mpris_request_player_list());
        }
    }

    async fn on_link_disconnected(&self, device_id: &str, link_id: u64) {
        let (became_unreachable, sftp_opt, removed_unpaired) = {
            let mut st = self.inner.state.write().unwrap();
            let Some(dev) = st.devices.get_mut(device_id) else {
                return;
            };
            dev.active_links.retain(|l| l.link_id != link_id);
            if dev.share_link_id == Some(link_id) {
                dev.share_link_id = dev.active_links.last().map(|l| l.link_id);
                if dev.active_links.is_empty() {
                    dev.share_tx = None;
                }
            }
            let unreachable = dev.active_links.is_empty();
            let sftp = if unreachable {
                Some(Arc::clone(&dev.sftp))
            } else {
                None
            };
            (unreachable, sftp, false)
        };
        let _ = removed_unpaired;

        if became_unreachable {
            if let Some(sftp) = sftp_opt {
                let was_mounted = sftp.lock().await.mounted;
                unmount_sftp_locked(&sftp).await;
                if was_mounted {
                    dbus_api::emit_sftp_unmounted(self, device_id).await;
                }
            }
            dbus_api::emit_device_reachable(self, device_id, false).await;
            dbus_api::emit_daemon_device_visibility(self, device_id, false).await;
            dbus_api::emit_device_plugins_changed(self, device_id).await;
        }
    }

    pub fn send_device_packet(&self, device_id: &str, pkt: NetworkPacket) -> bool {
        let link = {
            let st = self.inner.state.read().unwrap();
            st.devices
                .get(device_id)
                .and_then(|d| d.primary_link().cloned())
        };
        link.is_some_and(|l| l.send(pkt))
    }

    async fn on_packet_received(&self, device_id: &str, _link_id: u64, pkt: NetworkPacket) {
        if pkt.packet_type == PACKET_TYPE_PAIR {
            self.handle_pair_packet(device_id, &pkt).await;
            return;
        }

        let (trusted, plugin_name, peer_ip, pinned_cert, device_name) = {
            let st = self.inner.state.read().unwrap();
            let Some(dev) = st.devices.get(device_id) else {
                return;
            };
            if !dev.trusted {
                return;
            }
            let pname = plugin_for_packet(&pkt.packet_type);
            let enabled = pname.map_or(true, |p| st.config.is_plugin_enabled(device_id, p));
            if !enabled {
                return;
            }
            (
                dev.trusted,
                pname,
                dev.primary_link().map(|l| l.peer_ip),
                Some(dev.cert_der.clone()).filter(|c| !c.is_empty()),
                dev.name.clone(),
            )
        };
        let _ = (trusted, plugin_name);

        match pkt.packet_type.as_str() {
            PACKET_TYPE_BATTERY => {
                let b = parse_battery_packet(&pkt);
                {
                    let mut st = self.inner.state.write().unwrap();
                    if let Some(dev) = st.devices.get_mut(device_id) {
                        dev.battery = b.clone();
                    }
                }
                dbus_api::emit_battery_refreshed(self, device_id, b.is_charging, b.charge).await;
            }
            PACKET_TYPE_CONNECTIVITY_REPORT => {
                if let Some(c) = parse_connectivity_packet(&pkt) {
                    {
                        let mut st = self.inner.state.write().unwrap();
                        if let Some(dev) = st.devices.get_mut(device_id) {
                            dev.connectivity = c.clone();
                        }
                    }
                    dbus_api::emit_connectivity_refreshed(
                        self,
                        device_id,
                        &c.network_type,
                        c.strength,
                    )
                    .await;
                }
            }
            PACKET_TYPE_MPRIS => {
                self.handle_mpris_packet(device_id, &pkt, peer_ip, pinned_cert)
                    .await;
            }
            PACKET_TYPE_TELEPHONY => {
                if pkt.get_bool("isCancel").unwrap_or(false) {
                    return;
                }
                let event = pkt.get_str("event").unwrap_or("").to_string();
                let number = pkt.get_str("phoneNumber").unwrap_or("").to_string();
                let contact = pkt
                    .get_str("contactName")
                    .unwrap_or(&number)
                    .to_string();
                if matches!(event.as_str(), "ringing" | "talking" | "missedCall") {
                    dbus_api::emit_telephony_call(self, device_id, &event, &number, &contact).await;
                }
            }
            PACKET_TYPE_NOTIFICATION => {
                self.handle_notification_packet(
                    device_id,
                    &device_name,
                    &pkt,
                    peer_ip,
                    pinned_cert,
                )
                .await;
            }
            PACKET_TYPE_SHARE_REQUEST => {
                let Some(ip) = peer_ip else {
                    return;
                };
                let app_c = self.clone();
                let dev_id_s = device_id.to_string();
                let conn_c = self.inner.conn.clone();
                let echo_c = Arc::clone(&self.inner.echo_guard);
                let id_c = Arc::clone(&self.inner.identity);
                let not_c = self.inner.notifier.clone();
                tokio::spawn(async move {
                    handle_incoming_share(
                        &pkt,
                        &dev_id_s,
                        &device_name,
                        ip,
                        id_c,
                        pinned_cert,
                        &conn_c,
                        &echo_c,
                        &not_c,
                        |url| {
                            let app_e = app_c.clone();
                            let did = dev_id_s.clone();
                            tokio::spawn(async move {
                                dbus_api::emit_share_received(&app_e, &did, &url).await;
                            });
                        },
                    )
                    .await;
                });
            }
            PACKET_TYPE_CLIPBOARD | PACKET_TYPE_CLIPBOARD_CONNECT => {
                let Some(content) = pkt.get_str("content") else {
                    return;
                };
                if pkt.packet_type == PACKET_TYPE_CLIPBOARD_CONNECT {
                    let ts = pkt.get_i64("timestamp").unwrap_or(0);
                    if ts <= 0 {
                        return;
                    }
                    let mut st = self.inner.state.write().unwrap();
                    let Some(dev) = st.devices.get_mut(device_id) else {
                        return;
                    };
                    if ts <= dev.last_clipboard_ts_ms {
                        return;
                    }
                    dev.last_clipboard_ts_ms = ts;
                }
                let _ = set_clipboard_text(&self.inner.conn, &self.inner.echo_guard, content).await;
            }
            PACKET_TYPE_SFTP => {
                self.handle_sftp_packet(device_id, &device_name, peer_ip, pkt)
                    .await;
            }
            PACKET_TYPE_PING => {
                let msg = pkt.get_str("message").unwrap_or("Ping!");
                let body = if msg.is_empty() { "Ping!" } else { msg };
                self.inner
                    .notifier
                    .send_simple(&device_name, body, "kdeconnect")
                    .await;
            }
            PACKET_TYPE_FINDMYPHONE_REQUEST => {
                self.inner
                    .notifier
                    .send_simple(&device_name, "端末を探すリクエスト", "preferences-desktop-notification-bell")
                    .await;
            }
            _ => {}
        }
    }

    async fn handle_mpris_packet(
        &self,
        device_id: &str,
        pkt: &NetworkPacket,
        peer_ip: Option<IpAddr>,
        pinned_cert: Option<Vec<u8>>,
    ) {
        let mut art_request: Option<(String, String)> = None;
        let mut status_requests: Vec<String> = Vec::new();
        let mut art_download: Option<(String, String, u16)> = None;

        {
            let mut st = self.inner.state.write().unwrap();
            let Some(dev) = st.devices.get_mut(device_id) else {
                return;
            };

            if pkt.has("playerList") {
                let list = pkt.get_string_list("playerList");
                dev.mpris.players.retain(|k, _| list.contains(k));
                for p in &list {
                    dev.mpris.players.entry(p.clone()).or_default();
                    status_requests.push(p.clone());
                }
                if dev.mpris.current_player.is_empty() || !list.contains(&dev.mpris.current_player)
                {
                    dev.mpris.current_player = list.into_iter().next().unwrap_or_default();
                }
            }

            if let Some(player_name) = pkt.get_str("player") {
                let p = player_name.to_string();
                let entry = dev.mpris.players.entry(p.clone()).or_default();
                if let Some(v) = pkt.get_bool("isPlaying") {
                    entry.is_playing = v;
                    if v {
                        dev.mpris.current_player = p.clone();
                    }
                }
                if dev.mpris.current_player.is_empty() {
                    dev.mpris.current_player = p.clone();
                }
                if let Some(v) = pkt.get_i64("volume") {
                    entry.volume = v as i32;
                }
                if let Some(v) = pkt.get_i64("length") {
                    entry.length = v as i32;
                }
                if let Some(v) = pkt.get_i64("pos") {
                    entry.last_position = v;
                    entry.last_position_time_ms = now_millis();
                }
                if let Some(v) = pkt.get_str("title") {
                    entry.title = v.to_string();
                }
                if let Some(v) = pkt.get_str("artist") {
                    entry.artist = v.to_string();
                }
                if let Some(v) = pkt.get_str("album") {
                    entry.album = v.to_string();
                }
                if let Some(v) = pkt.get_bool("canSeek") {
                    entry.can_seek = v;
                }
                if let Some(v) = pkt.get_str("albumArtUrl") {
                    if entry.album_art_url != v {
                        entry.album_art_url = v.to_string();
                        entry.local_album_art_url.clear();
                    }
                    if let Some(local) = album_art_cached_url(v) {
                        entry.local_album_art_url = local;
                    } else if let Some(port) = pkt.payload_port {
                        art_download = Some((p, v.to_string(), port));
                    } else if !v.is_empty() && dev.requested_album_art.insert(v.to_string()) {
                        art_request = Some((p, v.to_string()));
                    }
                } else if let Some(port) = pkt.payload_port {
                    if pkt.get_bool("transferringAlbumArt").unwrap_or(false)
                        && !entry.album_art_url.is_empty()
                    {
                        art_download = Some((p, entry.album_art_url.clone(), port));
                    }
                }
            }
        }

        for p in status_requests {
            self.send_device_packet(device_id, build_mpris_request_player_status(&p));
        }
        if let Some((player, url)) = art_request {
            self.send_device_packet(device_id, build_mpris_request_album_art(&player, &url));
        }
        if let (Some((player, remote_url, port)), Some(ip)) = (art_download, peer_ip) {
            let app_c = self.clone();
            let did = device_id.to_string();
            let id_c = Arc::clone(&self.inner.identity);
            tokio::spawn(async move {
                if let Some(local) =
                    fetch_and_cache_album_art(id_c, ip, port, &did, pinned_cert, &remote_url).await
                {
                    let mut updated = false;
                    {
                        let mut st = app_c.inner.state.write().unwrap();
                        if let Some(dev) = st.devices.get_mut(&did) {
                            if let Some(ps) = dev.mpris.players.get_mut(&player) {
                                if ps.album_art_url == remote_url {
                                    ps.local_album_art_url = local;
                                    updated = true;
                                }
                            }
                        }
                    }
                    if updated {
                        dbus_api::emit_mpris_changed(&app_c, &did).await;
                    }
                }
            });
        }

        dbus_api::emit_mpris_changed(self, device_id).await;
    }

    async fn handle_notification_packet(
        &self,
        device_id: &str,
        device_name: &str,
        pkt: &NetworkPacket,
        peer_ip: Option<IpAddr>,
        pinned_cert: Option<Vec<u8>>,
    ) {
        let internal_id = pkt.get_str("id").unwrap_or("").to_string();
        if internal_id.is_empty() {
            return;
        }
        if pkt.get_bool("isCancel").unwrap_or(false) {
            let removed = {
                let mut st = self.inner.state.write().unwrap();
                let Some(dev) = st.devices.get_mut(device_id) else {
                    return;
                };
                let key_opt = dev
                    .notifications
                    .iter()
                    .find(|(_, n)| n.internal_id == internal_id)
                    .map(|(k, _)| k.clone());
                key_opt.and_then(|k| dev.notifications.remove(&k))
            };
            if let Some(noti) = removed {
                if let Some(nid) = noti.desktop_nid {
                    self.inner.notifier.close_notification(nid).await;
                }
                dbus_api::unregister_notification_item(self, device_id, &noti.public_id).await;
                dbus_api::emit_notification_removed(self, device_id, &noti.public_id).await;
            }
            return;
        }

        let app_name = pkt.get_str("appName").unwrap_or("").to_string();
        let ticker = pkt.get_str("ticker").unwrap_or("").to_string();
        let title = pkt.get_str("title").unwrap_or("").to_string();
        let group_name = pkt.get_str("groupName").unwrap_or("").to_string();
        let is_conversation = pkt.get_bool("isConversation").unwrap_or(false);
        let is_group_conversation = pkt.get_bool("isGroupConversation").unwrap_or(false);
        let mut text = pkt.get_str("text").unwrap_or("").to_string();
        if is_conversation {
            if let Some(conv) = pkt.body.get("conversation").and_then(|v| v.as_array()) {
                if !conv.is_empty() {
                    text = format_conversation_text(conv, &title);
                }
            }
        }
        let dismissable = pkt.get_bool("isClearable").unwrap_or(true);
        let silent = pkt.get_bool("silent").unwrap_or(false);
        let reply_id = pkt.get_str("requestReplyId").unwrap_or("").to_string();
        let actions = pkt.get_string_list("actions");
        let payload_hash = pkt.get_str("payloadHash").unwrap_or("").to_string();
        let has_icon = pkt.payload_port.is_some() || !payload_hash.is_empty();

        let (public_id, mut noti_clone) = {
            let mut st = self.inner.state.write().unwrap();
            let seq = st.next_notification_seq;
            let Some(dev) = st.devices.get_mut(device_id) else {
                return;
            };
            let existing_key = dev
                .notifications
                .iter()
                .find(|(_, n)| n.internal_id == internal_id)
                .map(|(k, _)| k.clone());
            let pid = if let Some(k) = existing_key {
                k
            } else {
                st.next_notification_seq = seq + 1;
                seq.to_string()
            };
            let dev = st.devices.get_mut(device_id).unwrap();
            let prev_nid = dev.notifications.get(&pid).and_then(|n| n.desktop_nid);
            let prev_icon = dev
                .notifications
                .get(&pid)
                .map(|n| n.icon_path.clone())
                .unwrap_or_default();
            let n = PhoneNotification {
                public_id: pid.clone(),
                internal_id: internal_id.clone(),
                app_name,
                ticker,
                title,
                text,
                group_name,
                is_conversation,
                is_group_conversation,
                icon_path: prev_icon,
                dismissable,
                has_icon,
                silent,
                reply_id,
                actions,
                desktop_nid: prev_nid,
            };
            dev.notifications.insert(pid.clone(), n.clone());
            (pid, n)
        };

        if let (Some(port), Some(ip)) = (pkt.payload_port, peer_ip) {
            let hash_arg = if payload_hash.is_empty() {
                format!("noti_{public_id}")
            } else {
                payload_hash
            };
            if let Some(icon_path) = fetch_and_cache_notification_icon(
                Arc::clone(&self.inner.identity),
                ip,
                port,
                device_id,
                pinned_cert,
                &hash_arg,
            )
            .await
            {
                noti_clone.icon_path = icon_path.clone();
                let mut st = self.inner.state.write().unwrap();
                if let Some(n) = st
                    .devices
                    .get_mut(device_id)
                    .and_then(|d| d.notifications.get_mut(&public_id))
                {
                    n.icon_path = icon_path;
                }
            }
        }

        dbus_api::register_notification_item(self, device_id, &public_id).await;
        dbus_api::emit_notification_posted(self, device_id, &public_id).await;

        show_phone_desktop_notification(&self.inner.notifier, device_id, device_name, &mut noti_clone)
            .await;
        if let Some(nid) = noti_clone.desktop_nid {
            let mut st = self.inner.state.write().unwrap();
            if let Some(n) = st
                .devices
                .get_mut(device_id)
                .and_then(|d| d.notifications.get_mut(&public_id))
            {
                n.desktop_nid = Some(nid);
            }
        }
    }

    async fn handle_sftp_packet(
        &self,
        device_id: &str,
        device_name: &str,
        peer_ip: Option<IpAddr>,
        pkt: NetworkPacket,
    ) {
        let sftp_opt = {
            let st = self.inner.state.read().unwrap();
            st.devices.get(device_id).map(|d| Arc::clone(&d.sftp))
        };
        let Some(sftp) = sftp_opt else {
            return;
        };

        if let Some(err) = pkt.get_str("errorMessage") {
            let mut g = sftp.lock().await;
            g.mount_error = err.to_string();
            g.wait_notify.notify_waiters();
            return;
        }
        let Some(ip) = peer_ip else {
            let mut g = sftp.lock().await;
            g.mount_error = "Device address unknown".into();
            g.wait_notify.notify_waiters();
            return;
        };
        let key_path = {
            let st = self.inner.state.read().unwrap();
            st.config.private_key_path()
        };
        let app_m = self.clone();
        let app_u = self.clone();
        let did_m = device_id.to_string();
        let did_u = device_id.to_string();
        spawn_sftp_mount(
            sftp,
            device_id.to_string(),
            device_name.to_string(),
            ip,
            key_path,
            pkt,
            self.inner.notifier.clone(),
            move || {
                let app_c = app_m.clone();
                let did = did_m.clone();
                tokio::spawn(async move {
                    dbus_api::emit_sftp_mounted(&app_c, &did).await;
                });
            },
            move || {
                let app_c = app_u.clone();
                let did = did_u.clone();
                tokio::spawn(async move {
                    dbus_api::emit_sftp_unmounted(&app_c, &did).await;
                });
            },
        );
    }

    async fn handle_pair_packet(&self, device_id: &str, pkt: &NetworkPacket) {
        let pair = pkt.get_bool("pair").unwrap_or(false);
        if !pair {
            let (was_requested, was_trusted, nid_opt, sftp_opt) = {
                let mut st = self.inner.state.write().unwrap();
                let removed = st.config.trusted.remove(device_id).is_some();
                if removed {
                    st.config.save_trusted();
                }
                let Some(dev) = st.devices.get_mut(device_id) else {
                    return;
                };
                let wr = dev.pair_state == PairState::Requested;
                let wt = dev.trusted;
                let nid = dev.pending_pair_nid.take();
                dev.trusted = false;
                dev.pair_state = PairState::NotPaired;
                dev.pair_generation = dev.pair_generation.wrapping_add(1);
                dev.pairing_timestamp = None;
                (wr, wt, nid, Some(Arc::clone(&dev.sftp)))
            };
            self.sync_policy();
            if let Some(nid) = nid_opt {
                self.inner.notifier.close_notification(nid).await;
            }
            if let Some(sftp) = sftp_opt {
                let mounted = sftp.lock().await.mounted;
                unmount_sftp_locked(&sftp).await;
                if mounted {
                    dbus_api::emit_sftp_unmounted(self, device_id).await;
                }
            }
            if was_requested {
                dbus_api::emit_device_pairing_failed(self, device_id, "Canceled by other peer").await;
            }
            dbus_api::emit_device_pair_state(self, device_id, PairState::NotPaired as i32).await;
            dbus_api::emit_daemon_pairing_requests(self).await;
            if was_trusted {
                dbus_api::emit_device_plugins_changed(self, device_id).await;
            }
            return;
        }

        // pair == true
        let action = {
            let mut st = self.inner.state.write().unwrap();
            let Some(dev) = st.devices.get_mut(device_id) else {
                return;
            };
            if dev.trusted {
                // Already trusted locally; confirm back to peer.
                Ok(true)
            } else if dev.pair_state == PairState::Requested {
                Ok(false)
            } else {
                let ts = pkt.get_i64("timestamp");
                if dev.protocol_version >= 8 {
                    if let Some(t) = ts {
                        if (now_secs() - t).abs() > V8_TIMESTAMP_SKEW_SECS {
                            Err(())
                        } else {
                            Ok(false)
                        }
                    } else {
                        Ok(false)
                    }
                } else {
                    Ok(false)
                }
            }
        };

        match action {
            Err(()) => {
                let mut rej = NetworkPacket::new(PACKET_TYPE_PAIR);
                rej.set("pair", false);
                self.send_device_packet(device_id, rej);
            }
            Ok(true) => {
                let mut ok_pkt = NetworkPacket::new(PACKET_TYPE_PAIR);
                ok_pkt.set("pair", true);
                self.send_device_packet(device_id, ok_pkt);
            }
            Ok(false) => {
                let is_requested = {
                    let st = self.inner.state.read().unwrap();
                    st.devices
                        .get(device_id)
                        .is_some_and(|d| d.pair_state == PairState::Requested)
                };
                if is_requested {
                    self.complete_pairing(device_id).await;
                    return;
                }

                let (gen, dev_name, vkey, old_nid) = {
                    let mut st = self.inner.state.write().unwrap();
                    let Some(dev) = st.devices.get_mut(device_id) else {
                        return;
                    };
                    dev.pair_state = PairState::RequestedByPeer;
                    dev.pair_generation = dev.pair_generation.wrapping_add(1);
                    dev.pairing_timestamp = pkt.get_i64("timestamp");
                    let old = dev.pending_pair_nid.take();
                    let vk = dev.verification_key_with(&self.inner.identity.spki_der);
                    (dev.pair_generation, dev.name.clone(), vk, old)
                };
                if let Some(old) = old_nid {
                    self.inner.notifier.close_notification(old).await;
                }

                let mut hints = HashMap::new();
                hints.insert(
                    "desktop-entry",
                    zbus::zvariant::Value::from("org.kde.kdeconnect.daemon"),
                );
                let body = if vkey.is_empty() {
                    "ペア設定のリクエスト".to_string()
                } else {
                    format!("ペア設定のリクエスト\n確認キー: {vkey}")
                };
                let nid = self
                    .inner
                    .notifier
                    .notify(
                        0,
                        "kdeconnect",
                        &format!("ペア設定: {dev_name}"),
                        &body,
                        &["accept", "承認", "reject", "拒否"],
                        hints,
                        (PAIRING_TIMEOUT_SECS * 1000) as i32,
                        Some(NotifyCallback::Pairing {
                            device_id: device_id.to_string(),
                        }),
                    )
                    .await;
                {
                    let mut st = self.inner.state.write().unwrap();
                    if let Some(dev) = st.devices.get_mut(device_id) {
                        if dev.pair_state == PairState::RequestedByPeer && dev.pair_generation == gen
                        {
                            dev.pending_pair_nid = nid;
                        }
                    }
                }

                dbus_api::emit_device_pair_state(self, device_id, PairState::RequestedByPeer as i32)
                    .await;
                dbus_api::emit_daemon_pairing_requests(self).await;

                let app_t = self.clone();
                let did_t = device_id.to_string();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(PAIRING_TIMEOUT_SECS)).await;
                    app_t.expire_pairing(&did_t, gen).await;
                });
            }
        }
    }

    async fn expire_pairing(&self, device_id: &str, gen: u64) {
        let (expired, was_requested, nid_opt) = {
            let mut st = self.inner.state.write().unwrap();
            let Some(dev) = st.devices.get_mut(device_id) else {
                return;
            };
            if dev.pair_generation != gen
                || !matches!(
                    dev.pair_state,
                    PairState::Requested | PairState::RequestedByPeer
                )
            {
                return;
            }
            let wr = dev.pair_state == PairState::Requested;
            let nid = dev.pending_pair_nid.take();
            dev.pair_state = PairState::NotPaired;
            dev.pairing_timestamp = None;
            (true, wr, nid)
        };
        if !expired {
            return;
        }
        if let Some(nid) = nid_opt {
            self.inner.notifier.close_notification(nid).await;
        }
        let mut rej = NetworkPacket::new(PACKET_TYPE_PAIR);
        rej.set("pair", false);
        self.send_device_packet(device_id, rej);
        if was_requested {
            dbus_api::emit_device_pairing_failed(self, device_id, "Timed out").await;
        }
        dbus_api::emit_device_pair_state(self, device_id, PairState::NotPaired as i32).await;
        dbus_api::emit_daemon_pairing_requests(self).await;
    }

    pub async fn request_pairing(&self, device_id: &str) -> Result<(), String> {
        let gen = {
            let mut st = self.inner.state.write().unwrap();
            let dev = st
                .devices
                .get_mut(device_id)
                .ok_or_else(|| "Unknown device".to_string())?;
            if dev.trusted {
                return Ok(());
            }
            if !dev.is_reachable() {
                return Err("Device is not reachable".into());
            }
            dev.pair_state = PairState::Requested;
            dev.pair_generation = dev.pair_generation.wrapping_add(1);
            dev.pairing_timestamp = Some(now_secs());
            dev.pair_generation
        };

        let mut pkt = NetworkPacket::new(PACKET_TYPE_PAIR);
        pkt.set("pair", true);
        if let Some(ts) = {
            let st = self.inner.state.read().unwrap();
            st.devices.get(device_id).and_then(|d| d.pairing_timestamp)
        } {
            pkt.set("timestamp", ts);
        }
        if !self.send_device_packet(device_id, pkt) {
            return Err("Failed to send pair request".into());
        }

        dbus_api::emit_device_pair_state(self, device_id, PairState::Requested as i32).await;
        dbus_api::emit_daemon_pairing_requests(self).await;

        let app_t = self.clone();
        let did_t = device_id.to_string();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(PAIRING_TIMEOUT_SECS)).await;
            app_t.expire_pairing(&did_t, gen).await;
        });
        Ok(())
    }

    pub async fn accept_pairing(&self, device_id: &str) -> Result<(), String> {
        {
            let st = self.inner.state.read().unwrap();
            let dev = st
                .devices
                .get(device_id)
                .ok_or_else(|| "Unknown device".to_string())?;
            if dev.trusted {
                return Ok(());
            }
            if dev.pair_state != PairState::RequestedByPeer {
                return Err("No incoming pairing request".into());
            }
        }
        let mut pkt = NetworkPacket::new(PACKET_TYPE_PAIR);
        pkt.set("pair", true);
        self.send_device_packet(device_id, pkt);
        self.complete_pairing(device_id).await;
        Ok(())
    }

    pub async fn cancel_pairing(&self, device_id: &str) -> Result<(), String> {
        let nid_opt = {
            let mut st = self.inner.state.write().unwrap();
            let dev = st
                .devices
                .get_mut(device_id)
                .ok_or_else(|| "Unknown device".to_string())?;
            if dev.trusted {
                return Ok(());
            }
            dev.pair_state = PairState::NotPaired;
            dev.pair_generation = dev.pair_generation.wrapping_add(1);
            dev.pairing_timestamp = None;
            dev.pending_pair_nid.take()
        };
        if let Some(nid) = nid_opt {
            self.inner.notifier.close_notification(nid).await;
        }
        let mut pkt = NetworkPacket::new(PACKET_TYPE_PAIR);
        pkt.set("pair", false);
        self.send_device_packet(device_id, pkt);
        dbus_api::emit_device_pair_state(self, device_id, PairState::NotPaired as i32).await;
        dbus_api::emit_daemon_pairing_requests(self).await;
        Ok(())
    }

    pub async fn unpair(&self, device_id: &str) -> Result<(), String> {
        let (was_trusted, sftp_opt, nid_opt) = {
            let mut st = self.inner.state.write().unwrap();
            st.config.trusted.remove(device_id);
            st.config.save_trusted();
            let dev = st
                .devices
                .get_mut(device_id)
                .ok_or_else(|| "Unknown device".to_string())?;
            let wt = dev.trusted;
            dev.trusted = false;
            dev.pair_state = PairState::NotPaired;
            dev.pair_generation = dev.pair_generation.wrapping_add(1);
            dev.pairing_timestamp = None;
            let nid = dev.pending_pair_nid.take();
            (wt, Some(Arc::clone(&dev.sftp)), nid)
        };
        self.sync_policy();
        if let Some(nid) = nid_opt {
            self.inner.notifier.close_notification(nid).await;
        }
        if let Some(sftp) = sftp_opt {
            let mounted = sftp.lock().await.mounted;
            unmount_sftp_locked(&sftp).await;
            if mounted {
                dbus_api::emit_sftp_unmounted(self, device_id).await;
            }
        }
        let mut pkt = NetworkPacket::new(PACKET_TYPE_PAIR);
        pkt.set("pair", false);
        self.send_device_packet(device_id, pkt);

        dbus_api::emit_device_pair_state(self, device_id, PairState::NotPaired as i32).await;
        dbus_api::emit_daemon_pairing_requests(self).await;
        if was_trusted {
            dbus_api::emit_device_plugins_changed(self, device_id).await;
        }
        Ok(())
    }

    async fn complete_pairing(&self, device_id: &str) {
        let nid_opt = {
            let mut st = self.inner.state.write().unwrap();
            let Some(dev) = st.devices.get_mut(device_id) else {
                return;
            };
            dev.trusted = true;
            dev.pair_state = PairState::Paired;
            dev.pair_generation = dev.pair_generation.wrapping_add(1);
            dev.pairing_timestamp = None;
            let nid = dev.pending_pair_nid.take();
            let entry = TrustedDeviceEntry {
                id: dev.id.clone(),
                name: dev.name.clone(),
                device_type: dev.device_type.clone(),
                protocol_version: dev.protocol_version,
                certificate_pem: String::new(),
                certificate_der: dev.cert_der.clone(),
            };
            st.config.trusted.insert(device_id.to_string(), entry);
            st.config.save_trusted();
            nid
        };
        self.sync_policy();
        if let Some(nid) = nid_opt {
            self.inner.notifier.close_notification(nid).await;
        }
        dbus_api::emit_device_pair_state(self, device_id, PairState::Paired as i32).await;
        dbus_api::emit_daemon_pairing_requests(self).await;
        dbus_api::emit_device_plugins_changed(self, device_id).await;
        self.send_initial_plugin_sync(device_id);
    }

    // ---- Helpers called from D-Bus methods ----

    pub fn loaded_plugins(&self, device_id: &str) -> Vec<String> {
        let st = self.inner.state.read().unwrap();
        let Some(dev) = st.devices.get(device_id) else {
            return Vec::new();
        };
        if !dev.trusted || !dev.is_reachable() {
            return Vec::new();
        }
        ALL_PLUGINS
            .iter()
            .filter(|p| st.config.is_plugin_enabled(device_id, p))
            .map(|p| (*p).to_string())
            .collect()
    }

    pub fn share_urls(&self, device_id: &str, urls: Vec<String>, open: bool) -> Result<(), String> {
        let (tx, link) = {
            let st = self.inner.state.read().unwrap();
            let dev = st
                .devices
                .get(device_id)
                .ok_or_else(|| "Unknown device".to_string())?;
            if !dev.trusted || !dev.is_reachable() {
                return Err("Device is not connected".into());
            }
            if !st.config.is_plugin_enabled(device_id, "kdeconnect_share") {
                return Err("Share plugin is disabled".into());
            }
            (
                dev.share_tx.clone(),
                dev.primary_link()
                    .cloned()
                    .ok_or_else(|| "Device is not connected".to_string())?,
            )
        };

        for u in urls {
            let path_opt = if u.starts_with("file://") {
                Url::parse(&u).ok().and_then(|url| url.to_file_path().ok())
            } else if u.starts_with('/') {
                Some(PathBuf::from(&u))
            } else {
                None
            };

            if let Some(path) = path_opt {
                let item = build_share_upload_item(&path, open)?;
                let sender = tx
                    .as_ref()
                    .ok_or_else(|| "Share uploader unavailable".to_string())?;
                sender
                    .send(item)
                    .map_err(|_| "Share uploader stopped".to_string())?;
            } else {
                let mut pkt = NetworkPacket::new(PACKET_TYPE_SHARE_REQUEST);
                pkt.set("url", u.as_str());
                if !link.send(pkt) {
                    return Err("Failed to send URL".into());
                }
            }
        }
        Ok(())
    }

    pub fn share_text(&self, device_id: &str, text: String) -> Result<(), String> {
        let mut pkt = NetworkPacket::new(PACKET_TYPE_SHARE_REQUEST);
        pkt.set("text", text.as_str());
        if self.send_enabled_packet(device_id, "kdeconnect_share", pkt) {
            Ok(())
        } else {
            Err("Device unavailable or share disabled".into())
        }
    }

    pub fn send_enabled_packet(
        &self,
        device_id: &str,
        plugin: &str,
        pkt: NetworkPacket,
    ) -> bool {
        let link = {
            let st = self.inner.state.read().unwrap();
            let Some(dev) = st.devices.get(device_id) else {
                return false;
            };
            if !dev.trusted || !dev.is_reachable() || !st.config.is_plugin_enabled(device_id, plugin)
            {
                return false;
            }
            dev.primary_link().cloned()
        };
        link.is_some_and(|l| l.send(pkt))
    }

    pub async fn send_clipboard(&self, device_id: &str) -> Result<(), String> {
        let Some(text) = current_clipboard_to_send(&self.inner.conn).await else {
            return Ok(());
        };
        if self.send_enabled_packet(device_id, "kdeconnect_clipboard", build_clipboard_packet(&text)) {
            Ok(())
        } else {
            Err("Clipboard plugin unavailable".into())
        }
    }

    pub fn send_ring(&self, device_id: &str) -> Result<(), String> {
        if self.send_enabled_packet(device_id, "kdeconnect_findmyphone", build_findmyphone_packet())
        {
            Ok(())
        } else {
            Err("FindMyPhone plugin unavailable".into())
        }
    }

    pub fn send_ping(&self, device_id: &str, message: Option<&str>) -> Result<(), String> {
        if self.send_enabled_packet(device_id, "kdeconnect_ping", build_ping_packet(message)) {
            Ok(())
        } else {
            Err("Ping plugin unavailable".into())
        }
    }

    pub fn send_telephony_mute(&self, device_id: &str) {
        let _ = self.send_enabled_packet(
            device_id,
            "kdeconnect_telephony",
            crate::plugins::build_telephony_mute_packet(),
        );
    }

    pub fn send_mpris_action(&self, device_id: &str, action: &str) {
        let player = {
            let st = self.inner.state.read().unwrap();
            st.devices
                .get(device_id)
                .map(|d| d.mpris.current_player.clone())
                .unwrap_or_default()
        };
        if !player.is_empty() {
            let _ = self.send_enabled_packet(
                device_id,
                "kdeconnect_mprisremote",
                build_mpris_action_packet(&player, action),
            );
        }
    }

    pub fn send_mpris_seek(&self, device_id: &str, offset: i32) {
        let player = {
            let st = self.inner.state.read().unwrap();
            st.devices
                .get(device_id)
                .map(|d| d.mpris.current_player.clone())
                .unwrap_or_default()
        };
        if !player.is_empty() {
            let _ = self.send_enabled_packet(
                device_id,
                "kdeconnect_mprisremote",
                build_mpris_seek_packet(&player, offset),
            );
        }
    }

    pub fn send_mpris_volume(&self, device_id: &str, volume: i32) {
        let player = {
            let st = self.inner.state.read().unwrap();
            st.devices
                .get(device_id)
                .map(|d| d.mpris.current_player.clone())
                .unwrap_or_default()
        };
        if !player.is_empty() {
            let _ = self.send_enabled_packet(
                device_id,
                "kdeconnect_mprisremote",
                build_mpris_volume_packet(&player, volume),
            );
        }
    }

    pub fn send_mpris_position(&self, device_id: &str, pos: i32) {
        let player = {
            let st = self.inner.state.read().unwrap();
            st.devices
                .get(device_id)
                .map(|d| d.mpris.current_player.clone())
                .unwrap_or_default()
        };
        if !player.is_empty() {
            let _ = self.send_enabled_packet(
                device_id,
                "kdeconnect_mprisremote",
                build_mpris_position_packet(&player, pos),
            );
        }
    }

    pub fn request_mpris_player_list(&self, device_id: &str) {
        let _ = self.send_enabled_packet(
            device_id,
            "kdeconnect_mprisremote",
            build_mpris_request_player_list(),
        );
    }

    pub async fn dismiss_notification(&self, device_id: &str, public_id: &str) {
        let removed = {
            let mut st = self.inner.state.write().unwrap();
            st.devices
                .get_mut(device_id)
                .and_then(|d| d.notifications.remove(public_id))
        };
        if let Some(noti) = removed {
            let _ = self.send_enabled_packet(
                device_id,
                "kdeconnect_notifications",
                build_notification_dismiss(&noti.internal_id),
            );
            if let Some(nid) = noti.desktop_nid {
                self.inner.notifier.close_notification(nid).await;
            }
            dbus_api::unregister_notification_item(self, device_id, public_id).await;
            dbus_api::emit_notification_removed(self, device_id, public_id).await;
        }
    }

    pub fn reply_notification(&self, device_id: &str, reply_id: &str, message: &str) {
        if reply_id.is_empty() {
            return;
        }
        let _ = self.send_enabled_packet(
            device_id,
            "kdeconnect_notifications",
            build_notification_reply(reply_id, message),
        );
    }

    pub async fn sftp_mount_and_wait(&self, device_id: &str) -> Result<bool, String> {
        let sftp = {
            let st = self.inner.state.read().unwrap();
            let dev = st
                .devices
                .get(device_id)
                .ok_or_else(|| "Unknown device".to_string())?;
            if !dev.trusted || !dev.is_reachable() {
                return Err("Device is not connected".into());
            }
            if !st.config.is_plugin_enabled(device_id, "kdeconnect_sftp") {
                return Err("SFTP plugin is disabled".into());
            }
            Arc::clone(&dev.sftp)
        };

        let wait_notify = {
            let mut g = sftp.lock().await;
            if g.mounted {
                return Ok(true);
            }
            g.mount_error.clear();
            g.wait_notify.clone()
        };

        let notified = wait_notify.notified();
        tokio::pin!(notified);
        if !self.send_enabled_packet(device_id, "kdeconnect_sftp", build_sftp_browse_request()) {
            return Err("Failed to send SFTP request".into());
        }

        let _ = tokio::time::timeout(Duration::from_secs(15), notified).await;
        let g = sftp.lock().await;
        if !g.mounted && g.mount_error.is_empty() {
            drop(g);
            let mut gw = sftp.lock().await;
            gw.mount_error = "Timed out waiting for phone SFTP response".into();
            return Ok(false);
        }
        Ok(g.mounted)
    }

    pub async fn sftp_mount_nonblocking(&self, device_id: &str) -> Result<(), String> {
        let already = {
            let st = self.inner.state.read().unwrap();
            let dev = st
                .devices
                .get(device_id)
                .ok_or_else(|| "Unknown device".to_string())?;
            Arc::clone(&dev.sftp)
        };
        if already.lock().await.mounted {
            return Ok(());
        }
        if !self.send_enabled_packet(device_id, "kdeconnect_sftp", build_sftp_browse_request()) {
            return Err("Failed to send SFTP request".into());
        }
        Ok(())
    }

    pub async fn sftp_unmount(&self, device_id: &str) {
        let sftp_opt = {
            let st = self.inner.state.read().unwrap();
            st.devices.get(device_id).map(|d| Arc::clone(&d.sftp))
        };
        if let Some(sftp) = sftp_opt {
            let was_mounted = sftp.lock().await.mounted;
            unmount_sftp_locked(&sftp).await;
            if was_mounted {
                dbus_api::emit_sftp_unmounted(self, device_id).await;
            }
        }
    }

    pub fn plugin_icon_name(plugin: &str) -> &'static str {
        match plugin {
            "kdeconnect_battery" => "battery-full",
            "kdeconnect_clipboard" => "edit-paste",
            "kdeconnect_connectivity_report" => "network-cellular",
            "kdeconnect_findmyphone" => "irc-voice",
            "kdeconnect_mprisremote" => "media-playback-start",
            "kdeconnect_notifications" => "notifications",
            "kdeconnect_ping" => "dialog-information",
            "kdeconnect_sftp" => "system-file-manager",
            "kdeconnect_share" => "document-send",
            "kdeconnect_telephony" => "call-start",
            _ => "kdeconnect",
        }
    }

    pub fn current_mpris_player(&self, device_id: &str) -> MprisPlayerState {
        let st = self.inner.state.read().unwrap();
        st.devices
            .get(device_id)
            .and_then(|d| {
                d.mpris
                    .players
                    .get(&d.mpris.current_player)
                    .or_else(|| d.mpris.players.values().next())
            })
            .cloned()
            .unwrap_or_default()
    }
}

fn plugin_for_packet(pkt_type: &str) -> Option<&'static str> {
    match pkt_type {
        PACKET_TYPE_BATTERY => Some("kdeconnect_battery"),
        PACKET_TYPE_CONNECTIVITY_REPORT => Some("kdeconnect_connectivity_report"),
        PACKET_TYPE_MPRIS => Some("kdeconnect_mprisremote"),
        PACKET_TYPE_TELEPHONY => Some("kdeconnect_telephony"),
        PACKET_TYPE_NOTIFICATION => Some("kdeconnect_notifications"),
        PACKET_TYPE_SHARE_REQUEST | crate::packet::PACKET_TYPE_SHARE_REQUEST_UPDATE => {
            Some("kdeconnect_share")
        }
        PACKET_TYPE_FINDMYPHONE_REQUEST => Some("kdeconnect_findmyphone"),
        PACKET_TYPE_CLIPBOARD
        | PACKET_TYPE_CLIPBOARD_CONNECT
        | crate::packet::PACKET_TYPE_CLIPBOARD_FILE => Some("kdeconnect_clipboard"),
        PACKET_TYPE_SFTP => Some("kdeconnect_sftp"),
        PACKET_TYPE_PING => Some("kdeconnect_ping"),
        _ => None,
    }
}

fn detect_local_device_type() -> String {
    if let Ok(raw) = fs::read_to_string("/sys/class/dmi/id/chassis_type") {
        if let Ok(code) = raw.trim().parse::<u32>() {
            if matches!(code, 8 | 9 | 10 | 11 | 14 | 30 | 31 | 32) {
                return "laptop".into();
            }
        }
    }
    "desktop".into()
}
