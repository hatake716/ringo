use serde_json::{Map, Value};
use std::time::{SystemTime, UNIX_EPOCH};

pub const PROTOCOL_VERSION: i32 = 8;
pub const PACKET_TYPE_IDENTITY: &str = "kdeconnect.identity";
pub const PACKET_TYPE_PAIR: &str = "kdeconnect.pair";
pub const PACKET_TYPE_PING: &str = "kdeconnect.ping";
pub const PACKET_TYPE_BATTERY: &str = "kdeconnect.battery";
pub const PACKET_TYPE_CONNECTIVITY_REPORT: &str = "kdeconnect.connectivity_report";
pub const PACKET_TYPE_MPRIS: &str = "kdeconnect.mpris";
pub const PACKET_TYPE_MPRIS_REQUEST: &str = "kdeconnect.mpris.request";
pub const PACKET_TYPE_TELEPHONY: &str = "kdeconnect.telephony";
pub const PACKET_TYPE_TELEPHONY_REQUEST_MUTE: &str = "kdeconnect.telephony.request_mute";
pub const PACKET_TYPE_NOTIFICATION: &str = "kdeconnect.notification";
pub const PACKET_TYPE_NOTIFICATION_REQUEST: &str = "kdeconnect.notification.request";
pub const PACKET_TYPE_NOTIFICATION_REPLY: &str = "kdeconnect.notification.reply";
pub const PACKET_TYPE_NOTIFICATION_ACTION: &str = "kdeconnect.notification.action";
pub const PACKET_TYPE_SHARE_REQUEST: &str = "kdeconnect.share.request";
pub const PACKET_TYPE_SHARE_REQUEST_UPDATE: &str = "kdeconnect.share.request.update";
pub const PACKET_TYPE_FINDMYPHONE_REQUEST: &str = "kdeconnect.findmyphone.request";
pub const PACKET_TYPE_CLIPBOARD: &str = "kdeconnect.clipboard";
pub const PACKET_TYPE_CLIPBOARD_CONNECT: &str = "kdeconnect.clipboard.connect";
pub const PACKET_TYPE_CLIPBOARD_FILE: &str = "kdeconnect.clipboard.file";
pub const PACKET_TYPE_SFTP: &str = "kdeconnect.sftp";
pub const PACKET_TYPE_SFTP_REQUEST: &str = "kdeconnect.sftp.request";

pub const INCOMING_CAPABILITIES: &[&str] = &[
    PACKET_TYPE_BATTERY,
    PACKET_TYPE_CLIPBOARD,
    PACKET_TYPE_CLIPBOARD_CONNECT,
    PACKET_TYPE_CLIPBOARD_FILE,
    PACKET_TYPE_CONNECTIVITY_REPORT,
    PACKET_TYPE_MPRIS,
    PACKET_TYPE_NOTIFICATION,
    PACKET_TYPE_PING,
    PACKET_TYPE_SFTP,
    PACKET_TYPE_SHARE_REQUEST,
    PACKET_TYPE_TELEPHONY,
];

pub const OUTGOING_CAPABILITIES: &[&str] = &[
    PACKET_TYPE_BATTERY,
    PACKET_TYPE_CLIPBOARD,
    PACKET_TYPE_CLIPBOARD_CONNECT,
    PACKET_TYPE_CLIPBOARD_FILE,
    PACKET_TYPE_FINDMYPHONE_REQUEST,
    PACKET_TYPE_MPRIS_REQUEST,
    PACKET_TYPE_NOTIFICATION_ACTION,
    PACKET_TYPE_NOTIFICATION_REPLY,
    PACKET_TYPE_NOTIFICATION_REQUEST,
    PACKET_TYPE_PING,
    PACKET_TYPE_SFTP_REQUEST,
    PACKET_TYPE_SHARE_REQUEST,
    PACKET_TYPE_SHARE_REQUEST_UPDATE,
    PACKET_TYPE_TELEPHONY_REQUEST_MUTE,
];

pub const ALL_PLUGINS: &[&str] = &[
    "kdeconnect_battery",
    "kdeconnect_clipboard",
    "kdeconnect_connectivity_report",
    "kdeconnect_findmyphone",
    "kdeconnect_mprisremote",
    "kdeconnect_notifications",
    "kdeconnect_ping",
    "kdeconnect_sftp",
    "kdeconnect_share",
    "kdeconnect_telephony",
];

#[derive(Debug, Clone)]
pub struct NetworkPacket {
    pub packet_type: String,
    pub body: Map<String, Value>,
    pub payload_size: Option<i64>,
    pub payload_port: Option<u16>,
}

impl NetworkPacket {
    pub fn new(packet_type: impl Into<String>) -> Self {
        Self {
            packet_type: packet_type.into(),
            body: Map::new(),
            payload_size: None,
            payload_port: None,
        }
    }

    #[allow(dead_code)]
    pub fn with_body(packet_type: impl Into<String>, body: Map<String, Value>) -> Self {
        Self {
            packet_type: packet_type.into(),
            body,
            payload_size: None,
            payload_port: None,
        }
    }

    pub fn set(&mut self, key: impl Into<String>, val: impl Into<Value>) {
        self.body.insert(key.into(), val.into());
    }

    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.body.get(key).and_then(|v| v.as_str())
    }

    pub fn get_bool(&self, key: &str) -> Option<bool> {
        self.body.get(key).and_then(|v| v.as_bool())
    }

    pub fn get_i64(&self, key: &str) -> Option<i64> {
        self.body.get(key).and_then(|v| v.as_i64())
    }

    pub fn get_string_list(&self, key: &str) -> Vec<String> {
        self.body
            .get(key)
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(ToString::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn has(&self, key: &str) -> bool {
        self.body.contains_key(key)
    }

    pub fn serialize(&self) -> Vec<u8> {
        let mut root = Map::new();
        root.insert("id".to_string(), Value::from(now_millis()));
        root.insert("type".to_string(), Value::from(self.packet_type.clone()));
        root.insert("body".to_string(), Value::Object(self.body.clone()));
        if let Some(sz) = self.payload_size {
            root.insert("payloadSize".to_string(), Value::from(sz));
            let mut info = Map::new();
            if let Some(port) = self.payload_port {
                info.insert("port".to_string(), Value::from(port));
            }
            root.insert("payloadTransferInfo".to_string(), Value::Object(info));
        }
        let mut out = serde_json::to_vec(&Value::Object(root)).unwrap_or_default();
        out.push(b'\n');
        out
    }

    pub fn unserialize(line: &[u8]) -> Result<Self, String> {
        let trimmed = std::str::from_utf8(line)
            .map_err(|e| format!("invalid utf8 packet: {e}"))?
            .trim();
        let val: Value =
            serde_json::from_str(trimmed).map_err(|e| format!("invalid json packet: {e}"))?;
        let obj = val.as_object().ok_or("packet is not a JSON object")?;
        let packet_type = obj
            .get("type")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or("packet has no type")?
            .to_string();
        let mut body = obj
            .get("body")
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();
        if let Some(dev_id) = body.get("deviceId").and_then(|v| v.as_str()) {
            let filtered = filter_non_exportable_characters(dev_id);
            body.insert("deviceId".to_string(), Value::String(filtered));
        }
        let payload_size = obj.get("payloadSize").and_then(|v| v.as_i64());
        let payload_port = obj
            .get("payloadTransferInfo")
            .and_then(|v| v.as_object())
            .and_then(|m| m.get("port"))
            .and_then(|v| v.as_u64())
            .and_then(|p| u16::try_from(p).ok());
        Ok(Self {
            packet_type,
            body,
            payload_size,
            payload_port,
        })
    }
}

pub fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn filter_non_exportable_characters(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

pub fn filter_device_name(input: &str) -> String {
    const INVALID: &[char] = &['"', '\'', ',', ';', ':', '.', '!', '?', '(', ')', '[', ']', '<', '>'];
    input
        .chars()
        .filter(|c| !INVALID.contains(c))
        .take(32)
        .collect()
}

pub fn is_valid_device_id(id: &str) -> bool {
    let len = id.len();
    (32..=38).contains(&len)
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub fn is_valid_identity_packet(pkt: &NetworkPacket) -> bool {
    if pkt.packet_type != PACKET_TYPE_IDENTITY {
        return false;
    }
    let name_ok = pkt
        .get_str("deviceName")
        .map(|n| !filter_device_name(n).is_empty())
        .unwrap_or(false);
    let id_ok = pkt
        .get_str("deviceId")
        .map(is_valid_device_id)
        .unwrap_or(false);
    name_ok && id_ok
}

pub fn build_identity_packet(
    device_id: &str,
    device_name: &str,
    device_type: &str,
    tcp_port: Option<u16>,
    include_caps: bool,
) -> NetworkPacket {
    let mut np = NetworkPacket::new(PACKET_TYPE_IDENTITY);
    np.set("deviceId", device_id);
    np.set("deviceName", device_name);
    np.set("deviceType", device_type);
    np.set("protocolVersion", PROTOCOL_VERSION);
    if include_caps {
        np.set(
            "incomingCapabilities",
            INCOMING_CAPABILITIES
                .iter()
                .map(|s| Value::String((*s).to_string()))
                .collect::<Vec<_>>(),
        );
        np.set(
            "outgoingCapabilities",
            OUTGOING_CAPABILITIES
                .iter()
                .map(|s| Value::String((*s).to_string()))
                .collect::<Vec<_>>(),
        );
    } else {
        np.set("incomingCapabilities", Vec::<Value>::new());
        np.set("outgoingCapabilities", Vec::<Value>::new());
    }
    if let Some(p) = tcp_port {
        np.set("tcpPort", p);
    }
    np
}

pub fn device_icon_for_status(device_type: &str, reachable: bool, trusted: bool) -> String {
    let prefix = match device_type {
        "phone" | "smartphone" | "unknown" => "smartphone",
        "desktop" | "laptop" => "laptop",
        other => other,
    };
    let suffix = if reachable {
        if trusted {
            "connected"
        } else {
            "disconnected"
        }
    } else {
        "trusted"
    };
    format!("{prefix}{suffix}")
}
