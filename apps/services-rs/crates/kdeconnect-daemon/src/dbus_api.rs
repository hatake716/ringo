use crate::daemon::{AppState, PairState};
use crate::packet::{filter_device_name, ALL_PLUGINS};
use std::collections::HashMap;
use zbus::interface;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedValue, Str, Value};

pub const DAEMON_PATH_PRIMARY: &str = "/modules/kdeconnect";
pub const DAEMON_PATH_ALIAS: &str = "/org/kde/kdeconnect/daemon";

fn device_path(id: &str) -> String {
    format!("{DAEMON_PATH_PRIMARY}/devices/{id}")
}

fn sub_path(id: &str, suffix: &str) -> String {
    format!("{DAEMON_PATH_PRIMARY}/devices/{id}/{suffix}")
}

fn noti_path(id: &str, public_id: &str) -> String {
    format!("{DAEMON_PATH_PRIMARY}/devices/{id}/notifications/{public_id}")
}

// ============================================================================
// org.kde.kdeconnect.daemon
// ============================================================================

#[derive(Clone)]
pub struct DaemonDbus {
    pub state: AppState,
}

#[interface(name = "org.kde.kdeconnect.daemon")]
impl DaemonDbus {
    #[zbus(name = "devices")]
    async fn devices(&self, only_reachable: bool, only_paired: bool) -> Vec<String> {
        let st = self.state.inner.state.read().unwrap();
        st.devices
            .values()
            .filter(|d| (!only_reachable || d.is_reachable()) && (!only_paired || d.trusted))
            .map(|d| d.id.clone())
            .collect()
    }

    #[zbus(name = "deviceNames")]
    async fn device_names(
        &self,
        only_reachable: bool,
        only_paired: bool,
    ) -> HashMap<String, String> {
        let st = self.state.inner.state.read().unwrap();
        st.devices
            .values()
            .filter(|d| (!only_reachable || d.is_reachable()) && (!only_paired || d.trusted))
            .map(|d| (d.id.clone(), d.name.clone()))
            .collect()
    }

    #[zbus(name = "deviceIdByName")]
    async fn device_id_by_name(&self, name: String) -> String {
        let st = self.state.inner.state.read().unwrap();
        st.devices
            .values()
            .find(|d| d.name == name)
            .map(|d| d.id.clone())
            .unwrap_or_default()
    }

    #[zbus(name = "forceOnNetworkChange")]
    async fn force_on_network_change(&self) {
        self.state.inner.lan.broadcast_identity().await;
    }

    #[zbus(name = "setAnnouncedName")]
    async fn set_announced_name_method(&self, new_name: String) {
        let filtered = filter_device_name(&new_name);
        {
            let mut st = self.state.inner.state.write().unwrap();
            st.config.announced_name = filtered.clone();
            st.config.save_main();
        }
        self.state.sync_policy();
        emit_daemon_announced_name(&self.state, &filtered).await;
        self.state.inner.lan.broadcast_identity().await;
    }

    #[zbus(name = "selfId")]
    async fn self_id(&self) -> String {
        self.state.inner.identity.device_id.clone()
    }

    #[zbus(name = "setCustomDevices")]
    async fn set_custom_devices_method(&self, addresses: Vec<String>) {
        self.apply_custom_devices(addresses).await;
    }

    #[zbus(name = "pairingRequests")]
    async fn pairing_requests(&self) -> Vec<String> {
        let st = self.state.inner.state.read().unwrap();
        st.devices
            .values()
            .filter(|d| d.pair_state == PairState::RequestedByPeer)
            .map(|d| d.id.clone())
            .collect()
    }

    #[zbus(property(emits_changed_signal = "true"), name = "announcedName")]
    async fn announced_name(&self) -> String {
        let st = self.state.inner.state.read().unwrap();
        st.config.announced_name.clone()
    }

    #[zbus(property, name = "announcedName")]
    async fn set_announced_name(&self, new_name: String) -> zbus::fdo::Result<()> {
        self.set_announced_name_method(new_name).await;
        Ok(())
    }

    #[zbus(property(emits_changed_signal = "true"), name = "customDevices")]
    async fn custom_devices(&self) -> Vec<String> {
        let st = self.state.inner.state.read().unwrap();
        st.config.custom_devices.clone()
    }

    #[zbus(property, name = "customDevices")]
    async fn set_custom_devices(&self, addresses: Vec<String>) -> zbus::fdo::Result<()> {
        self.apply_custom_devices(addresses).await;
        Ok(())
    }

    #[zbus(property, name = "isDiscoveringDevices")]
    async fn is_discovering_devices(&self) -> bool {
        true
    }

    #[zbus(property, name = "linkProviders")]
    async fn link_providers(&self) -> Vec<String> {
        vec!["LanLinkProvider".to_string()]
    }

    #[zbus(signal, name = "deviceAdded")]
    async fn device_added(ctx: &SignalEmitter<'_>, id: &str) -> zbus::Result<()>;

    #[zbus(signal, name = "deviceRemoved")]
    async fn device_removed(ctx: &SignalEmitter<'_>, id: &str) -> zbus::Result<()>;

    #[zbus(signal, name = "deviceVisibilityChanged")]
    async fn device_visibility_changed(
        ctx: &SignalEmitter<'_>,
        id: &str,
        is_visible: bool,
    ) -> zbus::Result<()>;

    #[zbus(signal, name = "deviceListChanged")]
    async fn device_list_changed(ctx: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal, name = "announcedNameChanged")]
    async fn sig_announced_name_changed(
        ctx: &SignalEmitter<'_>,
        announced_name: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal, name = "pairingRequestsChanged")]
    async fn pairing_requests_changed(ctx: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal, name = "customDevicesChanged")]
    async fn sig_custom_devices_changed(
        ctx: &SignalEmitter<'_>,
        custom_devices: Vec<String>,
    ) -> zbus::Result<()>;
}

impl DaemonDbus {
    async fn apply_custom_devices(&self, addresses: Vec<String>) {
        {
            let mut st = self.state.inner.state.write().unwrap();
            st.config.custom_devices = addresses.clone();
            st.config.save_main();
        }
        self.state.sync_policy();
        emit_daemon_custom_devices(&self.state, addresses).await;
        self.state.inner.lan.broadcast_identity().await;
    }
}

// ============================================================================
// org.kde.kdeconnect.device
// ============================================================================

#[derive(Clone)]
pub struct DeviceDbus {
    pub state: AppState,
    pub id: String,
}

#[interface(name = "org.kde.kdeconnect.device")]
impl DeviceDbus {
    #[zbus(property(emits_changed_signal = "true"), name = "name")]
    async fn name(&self) -> String {
        let st = self.state.inner.state.read().unwrap();
        st.devices
            .get(&self.id)
            .map(|d| d.name.clone())
            .unwrap_or_default()
    }

    #[zbus(property(emits_changed_signal = "true"), name = "type")]
    async fn device_type(&self) -> String {
        let st = self.state.inner.state.read().unwrap();
        st.devices
            .get(&self.id)
            .map(|d| d.device_type.clone())
            .unwrap_or_else(|| "unknown".into())
    }

    #[zbus(property(emits_changed_signal = "true"), name = "isReachable")]
    async fn is_reachable(&self) -> bool {
        let st = self.state.inner.state.read().unwrap();
        st.devices
            .get(&self.id)
            .is_some_and(|d| d.is_reachable())
    }

    #[zbus(property(emits_changed_signal = "true"), name = "isPaired")]
    async fn is_paired(&self) -> bool {
        let st = self.state.inner.state.read().unwrap();
        st.devices.get(&self.id).is_some_and(|d| d.trusted)
    }

    #[zbus(property(emits_changed_signal = "true"), name = "isPairRequested")]
    async fn is_pair_requested(&self) -> bool {
        let st = self.state.inner.state.read().unwrap();
        st.devices
            .get(&self.id)
            .is_some_and(|d| d.pair_state == PairState::Requested)
    }

    #[zbus(property(emits_changed_signal = "true"), name = "isPairRequestedByPeer")]
    async fn is_pair_requested_by_peer(&self) -> bool {
        let st = self.state.inner.state.read().unwrap();
        st.devices
            .get(&self.id)
            .is_some_and(|d| d.pair_state == PairState::RequestedByPeer)
    }

    #[zbus(property(emits_changed_signal = "true"), name = "supportedPlugins")]
    async fn supported_plugins(&self) -> Vec<String> {
        ALL_PLUGINS.iter().map(|s| (*s).to_string()).collect()
    }

    #[zbus(property(emits_changed_signal = "true"), name = "verificationKey")]
    async fn verification_key(&self) -> String {
        let st = self.state.inner.state.read().unwrap();
        st.devices
            .get(&self.id)
            .map(|d| d.verification_key_with(&self.state.inner.identity.spki_der))
            .unwrap_or_default()
    }

    #[zbus(property(emits_changed_signal = "true"), name = "statusIconName")]
    async fn status_icon_name(&self) -> String {
        let st = self.state.inner.state.read().unwrap();
        st.devices
            .get(&self.id)
            .map(|d| d.status_icon_name())
            .unwrap_or_else(|| "smartphone".into())
    }

    #[zbus(property, name = "iconName")]
    async fn icon_name(&self) -> String {
        let st = self.state.inner.state.read().unwrap();
        st.devices
            .get(&self.id)
            .map(|d| d.status_icon_name())
            .unwrap_or_else(|| "smartphone".into())
    }

    #[zbus(name = "requestPairing")]
    async fn request_pairing(&self) -> zbus::fdo::Result<()> {
        self.state
            .request_pairing(&self.id)
            .await
            .map_err(zbus::fdo::Error::Failed)
    }

    #[zbus(name = "acceptPairing")]
    async fn accept_pairing(&self) -> zbus::fdo::Result<()> {
        self.state
            .accept_pairing(&self.id)
            .await
            .map_err(zbus::fdo::Error::Failed)
    }

    #[zbus(name = "cancelPairing")]
    async fn cancel_pairing(&self) -> zbus::fdo::Result<()> {
        self.state
            .cancel_pairing(&self.id)
            .await
            .map_err(zbus::fdo::Error::Failed)
    }

    #[zbus(name = "unpair")]
    async fn unpair(&self) -> zbus::fdo::Result<()> {
        self.state
            .unpair(&self.id)
            .await
            .map_err(zbus::fdo::Error::Failed)
    }

    #[zbus(name = "pairStateAsInt")]
    async fn pair_state_as_int(&self) -> i32 {
        let st = self.state.inner.state.read().unwrap();
        st.devices
            .get(&self.id)
            .map(|d| d.pair_state as i32)
            .unwrap_or(0)
    }

    #[zbus(name = "reloadPlugins")]
    async fn reload_plugins(&self) {
        emit_device_plugins_changed(&self.state, &self.id).await;
    }

    #[zbus(name = "loadedPlugins")]
    async fn loaded_plugins(&self) -> Vec<String> {
        self.state.loaded_plugins(&self.id)
    }

    #[zbus(name = "hasPlugin")]
    async fn has_plugin(&self, name: String) -> bool {
        self.state.loaded_plugins(&self.id).contains(&name)
    }

    #[zbus(name = "isPluginEnabled")]
    async fn is_plugin_enabled(&self, plugin_name: String) -> bool {
        let st = self.state.inner.state.read().unwrap();
        st.config.is_plugin_enabled(&self.id, &plugin_name)
    }

    #[zbus(name = "setPluginEnabled")]
    async fn set_plugin_enabled(&self, plugin_name: String, enabled: bool) {
        {
            let mut st = self.state.inner.state.write().unwrap();
            st.config
                .set_plugin_enabled(&self.id, &plugin_name, enabled);
        }
        emit_device_plugins_changed(&self.state, &self.id).await;
    }

    #[zbus(name = "pluginIconName")]
    async fn plugin_icon_name(&self, plugin_name: String) -> String {
        AppState::plugin_icon_name(&plugin_name).to_string()
    }

    #[zbus(name = "encryptionInfo")]
    async fn encryption_info(&self) -> String {
        let st = self.state.inner.state.read().unwrap();
        let Some(dev) = st.devices.get(&self.id) else {
            return String::new();
        };
        let key = dev.verification_key_with(&self.state.inner.identity.spki_der);
        format!(
            "SHA256 fingerprint verification key: {key}\nProtocol version: {}",
            dev.protocol_version
        )
    }

    #[zbus(signal, name = "pluginsChanged")]
    async fn plugins_changed(ctx: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal, name = "reachableChanged")]
    async fn reachable_changed(ctx: &SignalEmitter<'_>, reachable: bool) -> zbus::Result<()>;

    #[zbus(signal, name = "pairStateChanged")]
    async fn pair_state_changed(ctx: &SignalEmitter<'_>, pair_state: i32) -> zbus::Result<()>;

    #[zbus(signal, name = "pairingFailed")]
    async fn pairing_failed(ctx: &SignalEmitter<'_>, error: &str) -> zbus::Result<()>;

    #[zbus(signal, name = "nameChanged")]
    async fn sig_name_changed(ctx: &SignalEmitter<'_>, name: &str) -> zbus::Result<()>;

    #[zbus(signal, name = "typeChanged")]
    async fn sig_type_changed(ctx: &SignalEmitter<'_>, dev_type: &str) -> zbus::Result<()>;

    #[zbus(signal, name = "statusIconNameChanged")]
    async fn sig_status_icon_name_changed(ctx: &SignalEmitter<'_>) -> zbus::Result<()>;
}

// ============================================================================
// org.kde.kdeconnect.device.battery
// ============================================================================

#[derive(Clone)]
pub struct BatteryDbus {
    pub state: AppState,
    pub id: String,
}

#[interface(name = "org.kde.kdeconnect.device.battery")]
impl BatteryDbus {
    #[zbus(property(emits_changed_signal = "true"), name = "charge")]
    async fn charge(&self) -> i32 {
        let st = self.state.inner.state.read().unwrap();
        st.devices
            .get(&self.id)
            .map(|d| d.battery.charge)
            .unwrap_or(-1)
    }

    #[zbus(property(emits_changed_signal = "true"), name = "isCharging")]
    async fn is_charging(&self) -> bool {
        let st = self.state.inner.state.read().unwrap();
        st.devices
            .get(&self.id)
            .is_some_and(|d| d.battery.is_charging)
    }

    #[zbus(signal, name = "refreshed")]
    async fn refreshed(
        ctx: &SignalEmitter<'_>,
        is_charging: bool,
        charge: i32,
    ) -> zbus::Result<()>;
}

// ============================================================================
// org.kde.kdeconnect.device.connectivity_report
// ============================================================================

#[derive(Clone)]
pub struct ConnectivityDbus {
    pub state: AppState,
    pub id: String,
}

#[interface(name = "org.kde.kdeconnect.device.connectivity_report")]
impl ConnectivityDbus {
    #[zbus(property(emits_changed_signal = "true"), name = "cellularNetworkType")]
    async fn cellular_network_type(&self) -> String {
        let st = self.state.inner.state.read().unwrap();
        st.devices
            .get(&self.id)
            .map(|d| d.connectivity.network_type.clone())
            .unwrap_or_default()
    }

    #[zbus(property(emits_changed_signal = "true"), name = "cellularNetworkStrength")]
    async fn cellular_network_strength(&self) -> i32 {
        let st = self.state.inner.state.read().unwrap();
        st.devices
            .get(&self.id)
            .map(|d| d.connectivity.strength)
            .unwrap_or(-1)
    }

    #[zbus(signal, name = "refreshed")]
    async fn refreshed(
        ctx: &SignalEmitter<'_>,
        network_type: &str,
        network_strength: i32,
    ) -> zbus::Result<()>;
}

// ============================================================================
// org.kde.kdeconnect.device.mprisremote
// ============================================================================

#[derive(Clone)]
pub struct MprisDbus {
    pub state: AppState,
    pub id: String,
}

#[interface(name = "org.kde.kdeconnect.device.mprisremote")]
impl MprisDbus {
    #[zbus(property(emits_changed_signal = "true"), name = "player")]
    async fn player(&self) -> String {
        let st = self.state.inner.state.read().unwrap();
        st.devices
            .get(&self.id)
            .map(|d| d.mpris.current_player.clone())
            .unwrap_or_default()
    }

    #[zbus(property, name = "player")]
    async fn set_player(&self, player: String) -> zbus::fdo::Result<()> {
        {
            let mut st = self.state.inner.state.write().unwrap();
            if let Some(d) = st.devices.get_mut(&self.id) {
                d.mpris.current_player = player;
            }
        }
        emit_mpris_changed(&self.state, &self.id).await;
        Ok(())
    }

    #[zbus(property(emits_changed_signal = "true"), name = "playerList")]
    async fn player_list(&self) -> Vec<String> {
        let st = self.state.inner.state.read().unwrap();
        st.devices
            .get(&self.id)
            .map(|d| d.mpris.players.keys().cloned().collect())
            .unwrap_or_default()
    }

    #[zbus(property(emits_changed_signal = "true"), name = "isPlaying")]
    async fn is_playing(&self) -> bool {
        self.state.current_mpris_player(&self.id).is_playing
    }

    #[zbus(property(emits_changed_signal = "true"), name = "volume")]
    async fn volume(&self) -> i32 {
        self.state.current_mpris_player(&self.id).volume
    }

    #[zbus(property, name = "volume")]
    async fn set_volume(&self, volume: i32) -> zbus::fdo::Result<()> {
        self.state.send_mpris_volume(&self.id, volume);
        Ok(())
    }

    #[zbus(property(emits_changed_signal = "true"), name = "length")]
    async fn length(&self) -> i32 {
        self.state.current_mpris_player(&self.id).length
    }

    #[zbus(property(emits_changed_signal = "true"), name = "position")]
    async fn position(&self) -> i32 {
        self.state.current_mpris_player(&self.id).current_position()
    }

    #[zbus(property, name = "position")]
    async fn set_position(&self, position: i32) -> zbus::fdo::Result<()> {
        self.state.send_mpris_position(&self.id, position);
        Ok(())
    }

    #[zbus(property(emits_changed_signal = "true"), name = "canSeek")]
    async fn can_seek(&self) -> bool {
        self.state.current_mpris_player(&self.id).can_seek
    }

    #[zbus(property(emits_changed_signal = "true"), name = "title")]
    async fn title(&self) -> String {
        self.state.current_mpris_player(&self.id).title
    }

    #[zbus(property(emits_changed_signal = "true"), name = "artist")]
    async fn artist(&self) -> String {
        self.state.current_mpris_player(&self.id).artist
    }

    #[zbus(property(emits_changed_signal = "true"), name = "album")]
    async fn album(&self) -> String {
        self.state.current_mpris_player(&self.id).album
    }

    #[zbus(property(emits_changed_signal = "true"), name = "albumArtUrl")]
    async fn album_art_url(&self) -> String {
        self.state.current_mpris_player(&self.id).album_art_url
    }

    #[zbus(property(emits_changed_signal = "true"), name = "localAlbumArtUrl")]
    async fn local_album_art_url(&self) -> String {
        self.state
            .current_mpris_player(&self.id)
            .local_album_art_url
    }

    #[zbus(name = "sendAction")]
    async fn send_action(&self, action: String) {
        self.state.send_mpris_action(&self.id, &action);
    }

    #[zbus(name = "seek")]
    async fn seek(&self, offset: i32) {
        self.state.send_mpris_seek(&self.id, offset);
    }

    #[zbus(name = "requestPlayerList")]
    async fn request_player_list(&self) {
        self.state.request_mpris_player_list(&self.id);
    }

    #[zbus(signal, name = "propertiesChanged")]
    async fn properties_changed(ctx: &SignalEmitter<'_>) -> zbus::Result<()>;
}

// ============================================================================
// org.kde.kdeconnect.device.telephony
// ============================================================================

#[derive(Clone)]
pub struct TelephonyDbus {
    pub state: AppState,
    pub id: String,
}

#[interface(name = "org.kde.kdeconnect.device.telephony")]
impl TelephonyDbus {
    #[zbus(name = "sendMuteCall")]
    async fn send_mute_call(&self) {
        self.state.send_telephony_mute(&self.id);
    }

    #[zbus(signal, name = "callReceived")]
    async fn call_received(
        ctx: &SignalEmitter<'_>,
        event: &str,
        phone_number: &str,
        contact_name: &str,
    ) -> zbus::Result<()>;
}

// ============================================================================
// org.kde.kdeconnect.device.notifications & child notification
// ============================================================================

#[derive(Clone)]
pub struct NotificationsDbus {
    pub state: AppState,
    pub id: String,
}

#[interface(name = "org.kde.kdeconnect.device.notifications")]
impl NotificationsDbus {
    #[zbus(name = "activeNotifications")]
    async fn active_notifications(&self) -> Vec<String> {
        let st = self.state.inner.state.read().unwrap();
        st.devices
            .get(&self.id)
            .map(|d| d.notifications.keys().cloned().collect())
            .unwrap_or_default()
    }

    #[zbus(name = "sendReply")]
    async fn send_reply(&self, reply_id: String, message: String) {
        self.state
            .reply_notification(&self.id, &reply_id, &message);
    }

    #[zbus(signal, name = "notificationPosted")]
    async fn notification_posted(ctx: &SignalEmitter<'_>, public_id: &str) -> zbus::Result<()>;

    #[zbus(signal, name = "notificationRemoved")]
    async fn notification_removed(ctx: &SignalEmitter<'_>, public_id: &str) -> zbus::Result<()>;

    #[zbus(signal, name = "allNotificationsRemoved")]
    async fn all_notifications_removed(ctx: &SignalEmitter<'_>) -> zbus::Result<()>;
}

#[derive(Clone)]
pub struct NotificationItemDbus {
    pub state: AppState,
    pub id: String,
    pub public_id: String,
}

impl NotificationItemDbus {
    fn snapshot(&self) -> Option<crate::plugins::PhoneNotification> {
        let st = self.state.inner.state.read().unwrap();
        st.devices
            .get(&self.id)
            .and_then(|d| d.notifications.get(&self.public_id).cloned())
    }
}

#[interface(name = "org.kde.kdeconnect.device.notifications.notification")]
impl NotificationItemDbus {
    #[zbus(property, name = "internalId")]
    async fn internal_id(&self) -> String {
        self.snapshot().map(|n| n.internal_id).unwrap_or_default()
    }

    #[zbus(property, name = "appName")]
    async fn app_name(&self) -> String {
        self.snapshot().map(|n| n.app_name).unwrap_or_default()
    }

    #[zbus(property, name = "ticker")]
    async fn ticker(&self) -> String {
        self.snapshot().map(|n| n.ticker).unwrap_or_default()
    }

    #[zbus(property, name = "title")]
    async fn title(&self) -> String {
        self.snapshot().map(|n| n.title).unwrap_or_default()
    }

    #[zbus(property, name = "text")]
    async fn text(&self) -> String {
        self.snapshot().map(|n| n.text).unwrap_or_default()
    }

    #[zbus(property, name = "iconPath")]
    async fn icon_path(&self) -> String {
        self.snapshot().map(|n| n.icon_path).unwrap_or_default()
    }

    #[zbus(property, name = "dismissable")]
    async fn dismissable(&self) -> bool {
        self.snapshot().is_some_and(|n| n.dismissable)
    }

    #[zbus(property, name = "hasIcon")]
    async fn has_icon(&self) -> bool {
        self.snapshot().is_some_and(|n| n.has_icon)
    }

    #[zbus(property, name = "silent")]
    async fn silent(&self) -> bool {
        self.snapshot().is_some_and(|n| n.silent)
    }

    #[zbus(property, name = "replyId")]
    async fn reply_id(&self) -> String {
        self.snapshot().map(|n| n.reply_id).unwrap_or_default()
    }

    #[zbus(name = "dismiss")]
    async fn dismiss(&self) {
        self.state
            .dismiss_notification(&self.id, &self.public_id)
            .await;
    }

    #[zbus(name = "reply")]
    async fn reply(&self, #[zbus(signal_emitter)] ctx: SignalEmitter<'_>) {
        let _ = Self::reply_requested(&ctx).await;
    }

    #[zbus(name = "sendReply")]
    async fn send_reply(&self, message: String) {
        if let Some(n) = self.snapshot() {
            self.state
                .reply_notification(&self.id, &n.reply_id, &message);
        }
    }

    #[zbus(signal, name = "replyRequested")]
    async fn reply_requested(ctx: &SignalEmitter<'_>) -> zbus::Result<()>;
}

// ============================================================================
// share, findmyphone, clipboard, sftp, ping
// ============================================================================

#[derive(Clone)]
pub struct ShareDbus {
    pub state: AppState,
    pub id: String,
}

#[interface(name = "org.kde.kdeconnect.device.share")]
impl ShareDbus {
    #[zbus(name = "shareUrl")]
    async fn share_url(&self, url: String) -> zbus::fdo::Result<()> {
        self.state
            .share_urls(&self.id, vec![url], false)
            .map_err(zbus::fdo::Error::Failed)
    }

    #[zbus(name = "shareUrls")]
    async fn share_urls(&self, urls: Vec<String>) -> zbus::fdo::Result<()> {
        self.state
            .share_urls(&self.id, urls, false)
            .map_err(zbus::fdo::Error::Failed)
    }

    #[zbus(name = "shareText")]
    async fn share_text(&self, text: String) -> zbus::fdo::Result<()> {
        self.state
            .share_text(&self.id, text)
            .map_err(zbus::fdo::Error::Failed)
    }

    #[zbus(name = "openFile")]
    async fn open_file(&self, file: String) -> zbus::fdo::Result<()> {
        self.state
            .share_urls(&self.id, vec![file], true)
            .map_err(zbus::fdo::Error::Failed)
    }

    #[zbus(signal, name = "shareReceived")]
    async fn share_received(ctx: &SignalEmitter<'_>, url: &str) -> zbus::Result<()>;
}

#[derive(Clone)]
pub struct FindMyPhoneDbus {
    pub state: AppState,
    pub id: String,
}

#[interface(name = "org.kde.kdeconnect.device.findmyphone")]
impl FindMyPhoneDbus {
    #[zbus(name = "ring")]
    async fn ring(&self) -> zbus::fdo::Result<()> {
        self.state
            .send_ring(&self.id)
            .map_err(zbus::fdo::Error::Failed)
    }
}

#[derive(Clone)]
pub struct ClipboardDbus {
    pub state: AppState,
    pub id: String,
}

#[interface(name = "org.kde.kdeconnect.device.clipboard")]
impl ClipboardDbus {
    #[zbus(name = "sendClipboard")]
    async fn send_clipboard(&self) -> zbus::fdo::Result<()> {
        self.state
            .send_clipboard(&self.id)
            .await
            .map_err(zbus::fdo::Error::Failed)
    }
}

#[derive(Clone)]
pub struct SftpDbus {
    pub state: AppState,
    pub id: String,
}

#[interface(name = "org.kde.kdeconnect.device.sftp")]
impl SftpDbus {
    #[zbus(name = "mount")]
    async fn mount(&self) -> zbus::fdo::Result<()> {
        self.state
            .sftp_mount_nonblocking(&self.id)
            .await
            .map_err(zbus::fdo::Error::Failed)
    }

    #[zbus(name = "unmount")]
    async fn unmount(&self) {
        self.state.sftp_unmount(&self.id).await;
    }

    #[zbus(name = "mountAndWait")]
    async fn mount_and_wait(&self) -> zbus::fdo::Result<bool> {
        self.state
            .sftp_mount_and_wait(&self.id)
            .await
            .map_err(zbus::fdo::Error::Failed)
    }

    #[zbus(name = "isMounted")]
    async fn is_mounted(&self) -> bool {
        let sftp_opt = {
            let st = self.state.inner.state.read().unwrap();
            st.devices.get(&self.id).map(|d| d.sftp.clone())
        };
        match sftp_opt {
            Some(s) => s.lock().await.mounted,
            None => false,
        }
    }

    #[zbus(name = "mountPoint")]
    async fn mount_point(&self) -> String {
        let sftp_opt = {
            let st = self.state.inner.state.read().unwrap();
            st.devices.get(&self.id).map(|d| d.sftp.clone())
        };
        match sftp_opt {
            Some(s) => s.lock().await.mount_point.to_string_lossy().into_owned(),
            None => String::new(),
        }
    }

    #[zbus(name = "getMountError")]
    async fn get_mount_error(&self) -> String {
        let sftp_opt = {
            let st = self.state.inner.state.read().unwrap();
            st.devices.get(&self.id).map(|d| d.sftp.clone())
        };
        match sftp_opt {
            Some(s) => s.lock().await.mount_error.clone(),
            None => String::new(),
        }
    }

    #[zbus(name = "getDirectories")]
    async fn get_directories(&self) -> HashMap<String, OwnedValue> {
        let sftp_opt = {
            let st = self.state.inner.state.read().unwrap();
            st.devices.get(&self.id).map(|d| d.sftp.clone())
        };
        let mut out = HashMap::new();
        if let Some(s) = sftp_opt {
            let dirs = s.lock().await.directories.clone();
            for (k, v) in dirs {
                if let Ok(ov) = OwnedValue::try_from(Value::from(Str::from(v))) {
                    out.insert(k, ov);
                }
            }
        }
        out
    }

    #[zbus(signal, name = "mounted")]
    async fn mounted(ctx: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal, name = "unmounted")]
    async fn unmounted(ctx: &SignalEmitter<'_>) -> zbus::Result<()>;
}

#[derive(Clone)]
pub struct PingDbus {
    pub state: AppState,
    pub id: String,
}

#[interface(name = "org.kde.kdeconnect.device.ping")]
impl PingDbus {
    #[zbus(name = "sendPing")]
    async fn send_ping(&self) -> zbus::fdo::Result<()> {
        self.state
            .send_ping(&self.id, None)
            .map_err(zbus::fdo::Error::Failed)
    }

    #[zbus(name = "sendPingMessage")]
    async fn send_ping_message(&self, custom_message: String) -> zbus::fdo::Result<()> {
        self.state
            .send_ping(&self.id, Some(&custom_message))
            .map_err(zbus::fdo::Error::Failed)
    }
}

// ============================================================================
// Registration and signal emitters
// ============================================================================

pub async fn register_daemon(state: &AppState) -> Result<(), String> {
    let os = state.inner.conn.object_server();
    let d = DaemonDbus {
        state: state.clone(),
    };
    os.at(DAEMON_PATH_PRIMARY, d.clone())
        .await
        .map_err(|e| format!("D-Bus register {DAEMON_PATH_PRIMARY}: {e}"))?;
    os.at(DAEMON_PATH_ALIAS, d)
        .await
        .map_err(|e| format!("D-Bus register {DAEMON_PATH_ALIAS}: {e}"))?;
    Ok(())
}

pub async fn register_device(state: &AppState, id: &str) -> Result<(), String> {
    let os = state.inner.conn.object_server();
    let dev_p = device_path(id);
    let _ = os
        .at(
            dev_p.as_str(),
            DeviceDbus {
                state: state.clone(),
                id: id.to_string(),
            },
        )
        .await;
    let _ = os
        .at(
            sub_path(id, "battery").as_str(),
            BatteryDbus {
                state: state.clone(),
                id: id.to_string(),
            },
        )
        .await;
    let _ = os
        .at(
            sub_path(id, "connectivity_report").as_str(),
            ConnectivityDbus {
                state: state.clone(),
                id: id.to_string(),
            },
        )
        .await;
    let _ = os
        .at(
            sub_path(id, "mprisremote").as_str(),
            MprisDbus {
                state: state.clone(),
                id: id.to_string(),
            },
        )
        .await;
    let _ = os
        .at(
            sub_path(id, "telephony").as_str(),
            TelephonyDbus {
                state: state.clone(),
                id: id.to_string(),
            },
        )
        .await;
    let _ = os
        .at(
            sub_path(id, "notifications").as_str(),
            NotificationsDbus {
                state: state.clone(),
                id: id.to_string(),
            },
        )
        .await;
    let _ = os
        .at(
            sub_path(id, "share").as_str(),
            ShareDbus {
                state: state.clone(),
                id: id.to_string(),
            },
        )
        .await;
    let _ = os
        .at(
            sub_path(id, "findmyphone").as_str(),
            FindMyPhoneDbus {
                state: state.clone(),
                id: id.to_string(),
            },
        )
        .await;
    let _ = os
        .at(
            sub_path(id, "clipboard").as_str(),
            ClipboardDbus {
                state: state.clone(),
                id: id.to_string(),
            },
        )
        .await;
    let _ = os
        .at(
            sub_path(id, "sftp").as_str(),
            SftpDbus {
                state: state.clone(),
                id: id.to_string(),
            },
        )
        .await;
    let _ = os
        .at(
            sub_path(id, "ping").as_str(),
            PingDbus {
                state: state.clone(),
                id: id.to_string(),
            },
        )
        .await;
    Ok(())
}

pub async fn register_notification_item(state: &AppState, id: &str, public_id: &str) {
    let os = state.inner.conn.object_server();
    let _ = os
        .at(
            noti_path(id, public_id).as_str(),
            NotificationItemDbus {
                state: state.clone(),
                id: id.to_string(),
                public_id: public_id.to_string(),
            },
        )
        .await;
}

pub async fn unregister_notification_item(state: &AppState, id: &str, public_id: &str) {
    let os = state.inner.conn.object_server();
    let _ = os
        .remove::<NotificationItemDbus, _>(noti_path(id, public_id).as_str())
        .await;
}

pub async fn emit_daemon_device_added(state: &AppState, id: &str) {
    let os = state.inner.conn.object_server();
    for p in [DAEMON_PATH_PRIMARY, DAEMON_PATH_ALIAS] {
        if let Ok(iface) = os.interface::<_, DaemonDbus>(p).await {
            let emitter = iface.signal_emitter();
            let _ = DaemonDbus::device_added(emitter, id).await;
            let _ = DaemonDbus::device_list_changed(emitter).await;
        }
    }
}

pub async fn emit_daemon_device_visibility(state: &AppState, id: &str, visible: bool) {
    let os = state.inner.conn.object_server();
    for p in [DAEMON_PATH_PRIMARY, DAEMON_PATH_ALIAS] {
        if let Ok(iface) = os.interface::<_, DaemonDbus>(p).await {
            let emitter = iface.signal_emitter();
            let _ = DaemonDbus::device_visibility_changed(emitter, id, visible).await;
            let _ = DaemonDbus::device_list_changed(emitter).await;
        }
    }
}

pub async fn emit_daemon_announced_name(state: &AppState, name: &str) {
    let os = state.inner.conn.object_server();
    for p in [DAEMON_PATH_PRIMARY, DAEMON_PATH_ALIAS] {
        if let Ok(iface) = os.interface::<_, DaemonDbus>(p).await {
            let emitter = iface.signal_emitter();
            let _ = iface.get().await.announced_name_changed(emitter).await;
            let _ = DaemonDbus::sig_announced_name_changed(emitter, name).await;
        }
    }
}

pub async fn emit_daemon_pairing_requests(state: &AppState) {
    let os = state.inner.conn.object_server();
    for p in [DAEMON_PATH_PRIMARY, DAEMON_PATH_ALIAS] {
        if let Ok(iface) = os.interface::<_, DaemonDbus>(p).await {
            let emitter = iface.signal_emitter();
            let _ = DaemonDbus::pairing_requests_changed(emitter).await;
        }
    }
}

pub async fn emit_daemon_custom_devices(state: &AppState, list: Vec<String>) {
    let os = state.inner.conn.object_server();
    for p in [DAEMON_PATH_PRIMARY, DAEMON_PATH_ALIAS] {
        if let Ok(iface) = os.interface::<_, DaemonDbus>(p).await {
            let emitter = iface.signal_emitter();
            let _ = iface.get().await.custom_devices_changed(emitter).await;
            let _ = DaemonDbus::sig_custom_devices_changed(emitter, list.clone()).await;
        }
    }
}

pub async fn emit_device_reachable(state: &AppState, id: &str, reachable: bool) {
    let os = state.inner.conn.object_server();
    if let Ok(iface) = os.interface::<_, DeviceDbus>(device_path(id).as_str()).await {
        let emitter = iface.signal_emitter();
        let dev = iface.get().await;
        let _ = dev.is_reachable_changed(emitter).await;
        let _ = dev.status_icon_name_changed(emitter).await;
        let _ = DeviceDbus::reachable_changed(emitter, reachable).await;
        let _ = DeviceDbus::sig_status_icon_name_changed(emitter).await;
    }
}

pub async fn emit_device_plugins_changed(state: &AppState, id: &str) {
    let os = state.inner.conn.object_server();
    if let Ok(iface) = os.interface::<_, DeviceDbus>(device_path(id).as_str()).await {
        let emitter = iface.signal_emitter();
        let _ = DeviceDbus::plugins_changed(emitter).await;
    }
}

pub async fn emit_device_pair_state(state: &AppState, id: &str, pair_state: i32) {
    let os = state.inner.conn.object_server();
    if let Ok(iface) = os.interface::<_, DeviceDbus>(device_path(id).as_str()).await {
        let emitter = iface.signal_emitter();
        let dev = iface.get().await;
        let _ = dev.is_paired_changed(emitter).await;
        let _ = dev.is_pair_requested_changed(emitter).await;
        let _ = dev.is_pair_requested_by_peer_changed(emitter).await;
        let _ = dev.verification_key_changed(emitter).await;
        let _ = dev.status_icon_name_changed(emitter).await;
        let _ = DeviceDbus::pair_state_changed(emitter, pair_state).await;
        let _ = DeviceDbus::sig_status_icon_name_changed(emitter).await;
    }
}

pub async fn emit_device_pairing_failed(state: &AppState, id: &str, msg: &str) {
    let os = state.inner.conn.object_server();
    if let Ok(iface) = os.interface::<_, DeviceDbus>(device_path(id).as_str()).await {
        let emitter = iface.signal_emitter();
        let _ = DeviceDbus::pairing_failed(emitter, msg).await;
    }
}

pub async fn emit_device_name_changed(state: &AppState, id: &str, name: &str) {
    let os = state.inner.conn.object_server();
    if let Ok(iface) = os.interface::<_, DeviceDbus>(device_path(id).as_str()).await {
        let emitter = iface.signal_emitter();
        let _ = iface.get().await.name_changed(emitter).await;
        let _ = DeviceDbus::sig_name_changed(emitter, name).await;
    }
}

pub async fn emit_device_type_changed(state: &AppState, id: &str, dev_type: &str) {
    let os = state.inner.conn.object_server();
    if let Ok(iface) = os.interface::<_, DeviceDbus>(device_path(id).as_str()).await {
        let emitter = iface.signal_emitter();
        let _ = iface.get().await.type_changed(emitter).await;
        let _ = DeviceDbus::sig_type_changed(emitter, dev_type).await;
    }
}

pub async fn emit_battery_refreshed(state: &AppState, id: &str, is_charging: bool, charge: i32) {
    let os = state.inner.conn.object_server();
    if let Ok(iface) = os
        .interface::<_, BatteryDbus>(sub_path(id, "battery").as_str())
        .await
    {
        let emitter = iface.signal_emitter();
        let b = iface.get().await;
        let _ = b.charge_changed(emitter).await;
        let _ = b.is_charging_changed(emitter).await;
        let _ = BatteryDbus::refreshed(emitter, is_charging, charge).await;
    }
}

pub async fn emit_connectivity_refreshed(
    state: &AppState,
    id: &str,
    network_type: &str,
    strength: i32,
) {
    let os = state.inner.conn.object_server();
    if let Ok(iface) = os
        .interface::<_, ConnectivityDbus>(sub_path(id, "connectivity_report").as_str())
        .await
    {
        let emitter = iface.signal_emitter();
        let c = iface.get().await;
        let _ = c.cellular_network_type_changed(emitter).await;
        let _ = c.cellular_network_strength_changed(emitter).await;
        let _ = ConnectivityDbus::refreshed(emitter, network_type, strength).await;
    }
}

pub async fn emit_mpris_changed(state: &AppState, id: &str) {
    let os = state.inner.conn.object_server();
    if let Ok(iface) = os
        .interface::<_, MprisDbus>(sub_path(id, "mprisremote").as_str())
        .await
    {
        let emitter = iface.signal_emitter();
        let m = iface.get().await;
        let _ = m.player_changed(emitter).await;
        let _ = m.player_list_changed(emitter).await;
        let _ = m.is_playing_changed(emitter).await;
        let _ = m.volume_changed(emitter).await;
        let _ = m.length_changed(emitter).await;
        let _ = m.position_changed(emitter).await;
        let _ = m.can_seek_changed(emitter).await;
        let _ = m.title_changed(emitter).await;
        let _ = m.artist_changed(emitter).await;
        let _ = m.album_changed(emitter).await;
        let _ = m.album_art_url_changed(emitter).await;
        let _ = m.local_album_art_url_changed(emitter).await;
        let _ = MprisDbus::properties_changed(emitter).await;
    }
}

pub async fn emit_telephony_call(
    state: &AppState,
    id: &str,
    event: &str,
    number: &str,
    contact: &str,
) {
    let os = state.inner.conn.object_server();
    if let Ok(iface) = os
        .interface::<_, TelephonyDbus>(sub_path(id, "telephony").as_str())
        .await
    {
        let emitter = iface.signal_emitter();
        let _ = TelephonyDbus::call_received(emitter, event, number, contact).await;
    }
}

pub async fn emit_notification_posted(state: &AppState, id: &str, public_id: &str) {
    let os = state.inner.conn.object_server();
    if let Ok(iface) = os
        .interface::<_, NotificationsDbus>(sub_path(id, "notifications").as_str())
        .await
    {
        let emitter = iface.signal_emitter();
        let _ = NotificationsDbus::notification_posted(emitter, public_id).await;
    }
}

pub async fn emit_notification_removed(state: &AppState, id: &str, public_id: &str) {
    let os = state.inner.conn.object_server();
    if let Ok(iface) = os
        .interface::<_, NotificationsDbus>(sub_path(id, "notifications").as_str())
        .await
    {
        let emitter = iface.signal_emitter();
        let _ = NotificationsDbus::notification_removed(emitter, public_id).await;
    }
}

pub async fn emit_share_received(state: &AppState, id: &str, url: &str) {
    let os = state.inner.conn.object_server();
    if let Ok(iface) = os
        .interface::<_, ShareDbus>(sub_path(id, "share").as_str())
        .await
    {
        let emitter = iface.signal_emitter();
        let _ = ShareDbus::share_received(emitter, url).await;
    }
}

pub async fn emit_sftp_mounted(state: &AppState, id: &str) {
    let os = state.inner.conn.object_server();
    if let Ok(iface) = os
        .interface::<_, SftpDbus>(sub_path(id, "sftp").as_str())
        .await
    {
        let emitter = iface.signal_emitter();
        let _ = SftpDbus::mounted(emitter).await;
    }
}

pub async fn emit_sftp_unmounted(state: &AppState, id: &str) {
    let os = state.inner.conn.object_server();
    if let Ok(iface) = os
        .interface::<_, SftpDbus>(sub_path(id, "sftp").as_str())
        .await
    {
        let emitter = iface.signal_emitter();
        let _ = SftpDbus::unmounted(emitter).await;
    }
}
