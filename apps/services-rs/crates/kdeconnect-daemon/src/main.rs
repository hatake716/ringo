mod avahi;
mod clipboard_bridge;
mod config;
mod crypto;
mod daemon;
mod dbus_api;
mod desktop_notify;
mod lan;
mod packet;
mod plugins;

use crate::config::KdeConnectConfig;
use crate::crypto::{load_or_generate_identity, verification_key};
use crate::daemon::AppState;
use crate::lan::{LanContext, LanEvent, LanSettings, PeerPolicySnapshot};
use crate::packet::{build_identity_packet, NetworkPacket, PACKET_TYPE_PING};
use crate::plugins::build_ping_packet;
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;
use zbus::fdo::RequestNameFlags;

const DAEMON_BUS_NAME: &str = "org.kde.kdeconnect";
const VERSION_STR: &str = "kdeconnectd 26.08.3";

#[tokio::main]
async fn main() {
    let mut replace = false;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--version" | "-v" => {
                println!("{VERSION_STR}");
                return;
            }
            "--help" | "-h" => {
                println!("Usage: kdeconnectd [--replace] [--self-check] [--version]");
                return;
            }
            "--replace" => replace = true,
            "--self-check" => {
                if let Err(e) = run_self_check().await {
                    eprintln!("kdeconnectd self-check failed: {e}");
                    std::process::exit(1);
                }
                println!("kdeconnectd self-check OK");
                return;
            }
            other => {
                eprintln!("Unknown option: {other}");
                std::process::exit(2);
            }
        }
    }

    let config_dir = std::env::var_os("KDECONNECT_CONFIG_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);

    let conn = match zbus::Connection::session().await {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Failed to connect to session D-Bus: {e}");
            std::process::exit(1);
        }
    };

    let flags = if replace {
        RequestNameFlags::AllowReplacement
            | RequestNameFlags::ReplaceExisting
            | RequestNameFlags::DoNotQueue
    } else {
        RequestNameFlags::AllowReplacement | RequestNameFlags::DoNotQueue
    };

    if let Err(e) = conn.request_name_with_flags(DAEMON_BUS_NAME, flags).await {
        eprintln!("Failed to claim D-Bus name {DAEMON_BUS_NAME}: {e}");
        std::process::exit(1);
    }

    let app = match AppState::start(conn, config_dir, LanSettings::default()).await {
        Ok(a) => a,
        Err(e) => {
            eprintln!("Failed to start kdeconnectd: {e}");
            std::process::exit(1);
        }
    };

    wait_shutdown_signal().await;
    app.shutdown().await;
}

async fn wait_shutdown_signal() {
    use tokio::signal::unix::{signal, SignalKind};
    let mut sigterm = signal(SignalKind::terminate()).ok();
    let mut sigint = signal(SignalKind::interrupt()).ok();
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = async {
            if let Some(ref mut s) = sigterm {
                let _ = s.recv().await;
            } else {
                std::future::pending::<()>().await;
            }
        } => {}
        _ = async {
            if let Some(ref mut s) = sigint {
                let _ = s.recv().await;
            } else {
                std::future::pending::<()>().await;
            }
        } => {}
    }
}

async fn run_self_check() -> Result<(), String> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "kdeconnectd-selfcheck-{}-{nanos}",
        std::process::id()
    ));
    let _ = std::fs::create_dir_all(&root);

    let res = run_self_check_inner(&root).await;
    let _ = std::fs::remove_dir_all(&root);
    res
}

async fn run_self_check_inner(root: &std::path::Path) -> Result<(), String> {
    let dir_a = root.join("a");
    let dir_b = root.join("b");
    let cfg_a = KdeConnectConfig::load(dir_a);
    let cfg_b = KdeConnectConfig::load(dir_b);

    let (id_a, gen_a) =
        load_or_generate_identity(&cfg_a.private_key_path(), &cfg_a.certificate_path())?;
    if !gen_a {
        return Err("expected identity A to be freshly generated".into());
    }
    let (id_a_reload, gen_a_reload) =
        load_or_generate_identity(&cfg_a.private_key_path(), &cfg_a.certificate_path())?;
    if gen_a_reload || id_a_reload.device_id != id_a.device_id {
        return Err("identity A reload did not preserve deviceId".into());
    }
    let (id_b, _) =
        load_or_generate_identity(&cfg_b.private_key_path(), &cfg_b.certificate_path())?;
    if id_a.device_id == id_b.device_id {
        return Err("generated duplicate deviceIds".into());
    }

    let vk1 = verification_key(&id_a.spki_der, &id_b.spki_der, Some(1700000000));
    let vk2 = verification_key(&id_b.spki_der, &id_a.spki_der, Some(1700000000));
    if vk1.len() != 8 || vk1 != vk2 {
        return Err(format!("verification_key mismatch: {vk1} vs {vk2}"));
    }

    let id_a = Arc::new(id_a);
    let id_b = Arc::new(id_b);

    let pol_a = Arc::new(RwLock::new(PeerPolicySnapshot {
        announced_name: "SelfCheckA".into(),
        device_type: "desktop".into(),
        custom_devices: Vec::new(),
        trusted: BTreeMap::new(),
    }));
    let pol_b = Arc::new(RwLock::new(PeerPolicySnapshot {
        announced_name: "SelfCheckB".into(),
        device_type: "phone".into(),
        custom_devices: Vec::new(),
        trusted: BTreeMap::new(),
    }));

    let (tx_a, mut rx_a) = mpsc::unbounded_channel();
    let (tx_b, mut rx_b) = mpsc::unbounded_channel();

    let ctx_a = LanContext::start(
        Arc::clone(&id_a),
        LanSettings {
            bind_addr: IpAddr::V4(Ipv4Addr::LOCALHOST),
            udp_port: 0,
            min_tcp_port: 25000,
            max_tcp_port: 26000,
            loopback_mode: true,
        },
        pol_a,
        tx_a,
    )
    .await?;

    let ctx_b = LanContext::start(
        Arc::clone(&id_b),
        LanSettings {
            bind_addr: IpAddr::V4(Ipv4Addr::LOCALHOST),
            udp_port: 0,
            min_tcp_port: 25000,
            max_tcp_port: 26000,
            loopback_mode: true,
        },
        pol_b,
        tx_b,
    )
    .await?;

    // Simulate UDP identity broadcast from A arriving on B's UDP port.
    let udp_pkt = build_identity_packet(
        &id_a.device_id,
        "SelfCheckA",
        "desktop",
        Some(ctx_a.tcp_port),
        false,
    );
    let sender = UdpSocket::bind("127.0.0.1:0").map_err(|e| format!("udp bind: {e}"))?;
    sender
        .send_to(
            &udp_pkt.serialize(),
            SocketAddr::from((Ipv4Addr::LOCALHOST, ctx_b.local_udp_port())),
        )
        .map_err(|e| format!("udp send_to: {e}"))?;

    let link_on_a = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(ev) = rx_a.recv().await {
            if let LanEvent::LinkConnected {
                device_id, link, ..
            } = ev
            {
                if device_id == id_b.device_id {
                    return Ok(link);
                }
            }
        }
        Err("channel A closed".to_string())
    })
    .await
    .map_err(|_| "timed out waiting for link on A".to_string())??;

    // Wait for B to register LinkConnected too, then send a ping from A to B.
    let mut _link_on_b = None;
    let mut ping_sent = false;
    let mut got_ping = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if _link_on_b.is_none() {
            match tokio::time::timeout(Duration::from_millis(200), rx_b.recv()).await {
                Ok(Some(LanEvent::LinkConnected {
                    device_id, link, ..
                })) if device_id == id_a.device_id => {
                    _link_on_b = Some(link);
                    let mut ping = build_ping_packet(Some("selfcheck"));
                    ping.set("nonce", 42);
                    if !link_on_a.send(ping) {
                        return Err("failed to send ping over TLS link".into());
                    }
                    ping_sent = true;
                }
                _ => {}
            }
        } else {
            match tokio::time::timeout(Duration::from_millis(200), rx_b.recv()).await {
                Ok(Some(LanEvent::PacketReceived {
                    device_id,
                    packet: NetworkPacket { packet_type, body, .. },
                    ..
                })) if device_id == id_a.device_id && packet_type == PACKET_TYPE_PING => {
                    if body.get("message").and_then(|v| v.as_str()) == Some("selfcheck") {
                        got_ping = true;
                        break;
                    }
                }
                _ => {}
            }
        }
    }

    if let Some(lb) = _link_on_b {
        lb.close();
    }
    link_on_a.close();
    if !ping_sent || !got_ping {
        return Err("loopback v8 mTLS handshake/ping exchange did not complete".into());
    }
    Ok(())
}
