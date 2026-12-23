use crate::config::TrustedDeviceEntry;
use crate::crypto::{
    build_client_config, build_server_config, parse_x509_info, DeviceIdentity,
};
use crate::packet::{
    build_identity_packet, filter_device_name, filter_non_exportable_characters,
    is_valid_identity_packet, NetworkPacket, PROTOCOL_VERSION,
};
use socket2::{Domain, Protocol, Socket, Type};
use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::os::unix::io::AsRawFd;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{mpsc, Mutex};
use tokio_rustls::{TlsAcceptor, TlsConnector};

pub const UDP_PORT: u16 = 1716;
pub const MIN_TCP_PORT: u16 = 1716;
pub const MAX_TCP_PORT: u16 = 1764;
pub const MIN_TRANSFER_PORT: u16 = 1739;
pub const MAX_TRANSFER_PORT: u16 = 1764;
const MAX_IDENTITY_PACKET_SIZE: usize = 8192;
const MAX_PACKET_SIZE: usize = 32 * 1024 * 1024;
const DELAY_SAME_DEVICE_MS: u128 = 500;

#[derive(Clone, Debug)]
pub struct LanSettings {
    pub bind_addr: IpAddr,
    pub udp_port: u16,
    pub min_tcp_port: u16,
    pub max_tcp_port: u16,
    pub loopback_mode: bool,
}

impl Default for LanSettings {
    fn default() -> Self {
        Self {
            bind_addr: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            udp_port: UDP_PORT,
            min_tcp_port: MIN_TCP_PORT,
            max_tcp_port: MAX_TCP_PORT,
            loopback_mode: false,
        }
    }
}

#[derive(Clone)]
pub struct PeerPolicySnapshot {
    pub announced_name: String,
    pub device_type: String,
    pub custom_devices: Vec<String>,
    pub trusted: BTreeMap<String, TrustedDeviceEntry>,
}

#[derive(Clone)]
pub struct DeviceLinkHandle {
    pub link_id: u64,
    pub peer_ip: IpAddr,
    pub tx: mpsc::UnboundedSender<NetworkPacket>,
    close_tx: tokio::sync::watch::Sender<bool>,
}

impl DeviceLinkHandle {
    pub fn send(&self, pkt: NetworkPacket) -> bool {
        self.tx.send(pkt).is_ok()
    }

    pub fn close(&self) {
        let _ = self.close_tx.send(true);
    }
}

pub enum LanEvent {
    LinkConnected {
        device_id: String,
        name: String,
        device_type: String,
        protocol_version: i32,
        cert_der: Vec<u8>,
        peer_ip: IpAddr,
        link: DeviceLinkHandle,
    },
    PacketReceived {
        device_id: String,
        link_id: u64,
        packet: NetworkPacket,
    },
    LinkDisconnected {
        device_id: String,
        link_id: u64,
    },
}

#[derive(Clone)]
pub struct LanContext {
    pub identity: Arc<DeviceIdentity>,
    pub settings: LanSettings,
    pub tcp_port: u16,
    pub policy: Arc<RwLock<PeerPolicySnapshot>>,
    pub events_tx: mpsc::UnboundedSender<LanEvent>,
    last_conn: Arc<Mutex<HashMap<String, Instant>>>,
    next_link_id: Arc<AtomicU64>,
    udp_socket: Arc<UdpSocket>,
}

impl LanContext {
    pub async fn start(
        identity: Arc<DeviceIdentity>,
        settings: LanSettings,
        policy: Arc<RwLock<PeerPolicySnapshot>>,
        events_tx: mpsc::UnboundedSender<LanEvent>,
    ) -> Result<Self, String> {
        let udp_raw = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))
            .map_err(|e| format!("failed to create UDP socket: {e}"))?;
        let _ = udp_raw.set_reuse_address(true);
        let _ = udp_raw.set_broadcast(true);
        let _ = udp_raw.set_nonblocking(true);
        let udp_bind_ip = match settings.bind_addr {
            IpAddr::V4(v4) => v4,
            IpAddr::V6(_) => Ipv4Addr::UNSPECIFIED,
        };
        udp_raw
            .bind(&SocketAddrV4::new(udp_bind_ip, settings.udp_port).into())
            .map_err(|e| format!("failed to bind UDP port {}: {e}", settings.udp_port))?;
        let std_udp: std::net::UdpSocket = udp_raw.into();
        let udp_socket = Arc::new(
            UdpSocket::from_std(std_udp).map_err(|e| format!("tokio UDP error: {e}"))?,
        );

        let (listener, tcp_port) = bind_tcp_range(
            settings.bind_addr,
            settings.min_tcp_port,
            settings.max_tcp_port,
        )
        .await?;

        let ctx = Self {
            identity,
            settings,
            tcp_port,
            policy,
            events_tx,
            last_conn: Arc::new(Mutex::new(HashMap::new())),
            next_link_id: Arc::new(AtomicU64::new(1)),
            udp_socket,
        };

        ctx.spawn_udp_listener();
        ctx.spawn_tcp_listener(listener);
        ctx.broadcast_identity().await;
        Ok(ctx)
    }

    pub fn local_udp_port(&self) -> u16 {
        self.udp_socket
            .local_addr()
            .map(|a| a.port())
            .unwrap_or(self.settings.udp_port)
    }

    pub async fn broadcast_identity(&self) {
        if std::env::var_os("KDECONNECT_DISABLE_UDP_BROADCAST").is_some() {
            return;
        }
        let custom = self.policy.read().unwrap().custom_devices.clone();
        let mut dests = Vec::new();
        if self.settings.loopback_mode {
            dests.push(IpAddr::V4(Ipv4Addr::LOCALHOST));
        } else {
            dests.push(IpAddr::V4(Ipv4Addr::BROADCAST));
        }
        for c in custom {
            if let Ok(ip) = c.parse::<IpAddr>() {
                if !dests.contains(&ip) {
                    dests.push(ip);
                }
            }
        }
        self.send_udp_identity_to(&dests).await;
    }

    pub async fn send_udp_identity_to(&self, dests: &[IpAddr]) {
        let (name, dev_type) = {
            let p = self.policy.read().unwrap();
            (p.announced_name.clone(), p.device_type.clone())
        };
        let mut pkt = build_identity_packet(
            &self.identity.device_id,
            &name,
            &dev_type,
            Some(self.tcp_port),
            true,
        );
        let payload = pkt.serialize();

        if self.settings.loopback_mode {
            for ip in dests {
                let _ = self
                    .udp_socket
                    .send_to(&payload, SocketAddr::new(*ip, self.settings.udp_port))
                    .await;
            }
            return;
        }

        let local_ips = active_ipv4_addresses();
        if local_ips.is_empty() {
            for ip in dests {
                let _ = self
                    .udp_socket
                    .send_to(&payload, SocketAddr::new(*ip, self.settings.udp_port))
                    .await;
            }
            return;
        }

        for (src_ip, bcast_opt) in local_ips {
            let Ok(sock) = std::net::UdpSocket::bind(SocketAddrV4::new(src_ip, 0)) else {
                continue;
            };
            let _ = sock.set_broadcast(true);
            let mut targets: Vec<IpAddr> = dests.to_vec();
            if dests.contains(&IpAddr::V4(Ipv4Addr::BROADCAST)) {
                if let Some(bcast) = bcast_opt {
                    let b = IpAddr::V4(bcast);
                    if !targets.contains(&b) {
                        targets.push(b);
                    }
                }
            }
            for ip in targets {
                let target = SocketAddr::new(ip, self.settings.udp_port);
                if let Err(e) = sock.send_to(&payload, target) {
                    if e.raw_os_error() == Some(libc::EMSGSIZE) {
                        pkt.set("outgoingCapabilities", Vec::<serde_json::Value>::new());
                        pkt.set("incomingCapabilities", Vec::<serde_json::Value>::new());
                        let small = pkt.serialize();
                        let _ = sock.send_to(&small, target);
                    }
                }
            }
        }
    }

    fn spawn_udp_listener(&self) {
        let ctx = self.clone();
        tokio::spawn(async move {
            let mut buf = vec![0u8; 16384];
            loop {
                let Ok((n, peer)) = ctx.udp_socket.recv_from(&mut buf).await else {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                };
                if peer.ip().is_loopback() && !ctx.settings.loopback_mode {
                    continue;
                }
                let Ok(pkt) = NetworkPacket::unserialize(&buf[..n]) else {
                    continue;
                };
                if !is_valid_identity_packet(&pkt) {
                    continue;
                }
                let Some(dev_id) = pkt.get_str("deviceId").map(ToString::to_string) else {
                    continue;
                };
                if dev_id == ctx.identity.device_id {
                    continue;
                }
                let Some(tcp_port) = pkt.get_i64("tcpPort").and_then(|p| u16::try_from(p).ok())
                else {
                    continue;
                };
                if tcp_port < ctx.settings.min_tcp_port || tcp_port > ctx.settings.max_tcp_port {
                    continue;
                }

                {
                    let mut last = ctx.last_conn.lock().await;
                    let now = Instant::now();
                    if let Some(prev) = last.get(&dev_id) {
                        if now.duration_since(*prev).as_millis() < DELAY_SAME_DEVICE_MS {
                            continue;
                        }
                    }
                    last.insert(dev_id.clone(), now);
                }

                let proto = pkt.get_i64("protocolVersion").unwrap_or(0) as i32;
                let (trusted_cert, downgrade) = {
                    let pol = ctx.policy.read().unwrap();
                    if let Some(td) = pol.trusted.get(&dev_id) {
                        (
                            Some(td.certificate_der.clone()),
                            td.protocol_version > proto,
                        )
                    } else {
                        (None, false)
                    }
                };
                if downgrade {
                    continue;
                }

                let ctx_c = ctx.clone();
                let sender_ip = peer.ip();
                tokio::spawn(async move {
                    ctx_c
                        .connect_to_peer_from_udp(
                            sender_ip,
                            tcp_port,
                            pkt,
                            dev_id,
                            proto,
                            trusted_cert,
                        )
                        .await;
                });
            }
        });
    }

    async fn connect_to_peer_from_udp(
        &self,
        sender_ip: IpAddr,
        tcp_port: u16,
        udp_identity: NetworkPacket,
        device_id: String,
        protocol_version: i32,
        trusted_cert: Option<Vec<u8>>,
    ) {
        let addr = SocketAddr::new(sender_ip, tcp_port);
        let stream = match tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(addr)).await {
            Ok(Ok(s)) => s,
            _ => {
                // Reverse connection fallback (send our UDP identity directly)
                self.send_udp_identity_to(&[sender_ip]).await;
                return;
            }
        };
        configure_tcp_keepalive(&stream);

        let (name, dev_type) = {
            let p = self.policy.read().unwrap();
            (p.announced_name.clone(), p.device_type.clone())
        };
        let mut reply_id = build_identity_packet(
            &self.identity.device_id,
            &name,
            &dev_type,
            None,
            true,
        );
        reply_id.set("targetDeviceId", device_id.as_str());
        reply_id.set("targetProtocolVersion", protocol_version);

        let mut stream = stream;
        if stream.write_all(&reply_id.serialize()).await.is_err() || stream.flush().await.is_err() {
            self.send_udp_identity_to(&[sender_ip]).await;
            return;
        }

        // UDP receiver acts as TLS SERVER
        let Ok(srv_cfg) = build_server_config(&self.identity, &device_id, trusted_cert) else {
            return;
        };
        let acceptor = TlsAcceptor::from(srv_cfg);
        let Ok(Ok(mut tls)) =
            tokio::time::timeout(Duration::from_secs(5), acceptor.accept(stream)).await
        else {
            return;
        };

        let peer_cert_der = tls
            .get_ref()
            .1
            .peer_certificates()
            .and_then(|c| c.first())
            .map(|c| c.as_ref().to_vec());
        let Some(cert_der) = peer_cert_der else {
            return;
        };

        let final_identity = if protocol_version >= 8 {
            let my_id = build_identity_packet(
                &self.identity.device_id,
                &name,
                &dev_type,
                None,
                true,
            );
            if tls.write_all(&my_id.serialize()).await.is_err() || tls.flush().await.is_err() {
                return;
            }
            let Ok(Ok(sec_pkt)) = tokio::time::timeout(
                Duration::from_secs(5),
                read_identity_line(&mut tls),
            )
            .await
            else {
                return;
            };
            let sec_id = sec_pkt.get_str("deviceId").unwrap_or("");
            let sec_proto = sec_pkt.get_i64("protocolVersion").unwrap_or(0) as i32;
            if sec_id != device_id || sec_proto != protocol_version {
                return;
            }
            sec_pkt
        } else {
            udp_identity
        };

        self.finalize_tls_link(tls, sender_ip, cert_der, final_identity)
            .await;
    }

    fn spawn_tcp_listener(&self, listener: TcpListener) {
        let ctx = self.clone();
        tokio::spawn(async move {
            loop {
                let Ok((stream, peer)) = listener.accept().await else {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                };
                let ctx_c = ctx.clone();
                tokio::spawn(async move {
                    ctx_c.handle_incoming_tcp(stream, peer.ip()).await;
                });
            }
        });
    }

    async fn handle_incoming_tcp(&self, mut stream: TcpStream, peer_ip: IpAddr) {
        configure_tcp_keepalive(&stream);

        let Ok(Ok(plain_id)) =
            tokio::time::timeout(Duration::from_millis(1500), read_identity_line(&mut stream)).await
        else {
            return;
        };

        let target_dev = plain_id.get_str("targetDeviceId").unwrap_or("");
        if !target_dev.is_empty() && target_dev != self.identity.device_id {
            return;
        }
        let target_proto = plain_id.get_i64("targetProtocolVersion").unwrap_or(-1) as i32;
        if target_proto != -1 && target_proto != PROTOCOL_VERSION {
            return;
        }
        let Some(device_id) = plain_id.get_str("deviceId").map(ToString::to_string) else {
            return;
        };
        if device_id == self.identity.device_id {
            return;
        }
        let proto = plain_id.get_i64("protocolVersion").unwrap_or(0) as i32;

        let (name, dev_type, trusted_cert, downgrade) = {
            let pol = self.policy.read().unwrap();
            let (tc, dg) = if let Some(td) = pol.trusted.get(&device_id) {
                (Some(td.certificate_der.clone()), td.protocol_version > proto)
            } else {
                (None, false)
            };
            (pol.announced_name.clone(), pol.device_type.clone(), tc, dg)
        };
        if downgrade {
            return;
        }

        // TCP acceptor acts as TLS CLIENT
        let Ok(cli_cfg) = build_client_config(&self.identity, &device_id, trusted_cert) else {
            return;
        };
        let connector = TlsConnector::from(cli_cfg);
        let Ok(server_name) = rustls::pki_types::ServerName::try_from("kdeconnect.local") else {
            return;
        };
        let Ok(Ok(mut tls)) =
            tokio::time::timeout(Duration::from_secs(5), connector.connect(server_name, stream))
                .await
        else {
            return;
        };

        let peer_cert_der = tls
            .get_ref()
            .1
            .peer_certificates()
            .and_then(|c| c.first())
            .map(|c| c.as_ref().to_vec());
        let Some(cert_der) = peer_cert_der else {
            return;
        };

        let final_identity = if proto >= 8 {
            let Ok(Ok(sec_pkt)) = tokio::time::timeout(
                Duration::from_secs(5),
                read_identity_line(&mut tls),
            )
            .await
            else {
                return;
            };
            let sec_id = sec_pkt.get_str("deviceId").unwrap_or("");
            let sec_proto = sec_pkt.get_i64("protocolVersion").unwrap_or(0) as i32;
            if sec_id != device_id || sec_proto != proto {
                return;
            }
            let my_id = build_identity_packet(
                &self.identity.device_id,
                &name,
                &dev_type,
                None,
                true,
            );
            if tls.write_all(&my_id.serialize()).await.is_err() || tls.flush().await.is_err() {
                return;
            }
            sec_pkt
        } else {
            plain_id
        };

        self.finalize_tls_link(tls, peer_ip, cert_der, final_identity)
            .await;
    }

    async fn finalize_tls_link<S>(
        &self,
        tls: S,
        peer_ip: IpAddr,
        cert_der: Vec<u8>,
        identity_pkt: NetworkPacket,
    ) where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let Ok(info) = parse_x509_info(&cert_der) else {
            return;
        };
        let cert_id = filter_non_exportable_characters(&info.common_name);
        let Some(device_id) = identity_pkt.get_str("deviceId").map(ToString::to_string) else {
            return;
        };
        if cert_id != device_id {
            return;
        }

        let name = filter_device_name(identity_pkt.get_str("deviceName").unwrap_or("Device"));
        let device_type = identity_pkt
            .get_str("deviceType")
            .unwrap_or("unknown")
            .to_string();
        let protocol_version = identity_pkt.get_i64("protocolVersion").unwrap_or(8) as i32;

        let link_id = self.next_link_id.fetch_add(1, Ordering::SeqCst);
        let (tx, mut rx) = mpsc::unbounded_channel::<NetworkPacket>();
        let (close_tx, mut close_rx) = tokio::sync::watch::channel(false);

        let handle = DeviceLinkHandle {
            link_id,
            peer_ip,
            tx,
            close_tx,
        };

        let _ = self.events_tx.send(LanEvent::LinkConnected {
            device_id: device_id.clone(),
            name,
            device_type,
            protocol_version,
            cert_der,
            peer_ip,
            link: handle,
        });

        let (read_half, mut write_half) = tokio::io::split(tls);
        let mut reader = BufReader::new(read_half);
        let ev_tx = self.events_tx.clone();
        let dev_id_r = device_id.clone();

        tokio::spawn(async move {
            let mut line = Vec::new();
            loop {
                tokio::select! {
                    biased;
                    changed = close_rx.changed() => {
                        if changed.is_ok() && *close_rx.borrow() {
                            break;
                        }
                    }
                    pkt_opt = rx.recv() => {
                        match pkt_opt {
                            Some(pkt) => {
                                let bytes = pkt.serialize();
                                if write_half.write_all(&bytes).await.is_err()
                                    || write_half.flush().await.is_err()
                                {
                                    break;
                                }
                            }
                            None => break,
                        }
                    }
                    read_res = read_packet_line(&mut reader, &mut line) => {
                        match read_res {
                            Ok(true) => {
                                if let Ok(pkt) = NetworkPacket::unserialize(&line) {
                                    let _ = ev_tx.send(LanEvent::PacketReceived {
                                        device_id: dev_id_r.clone(),
                                        link_id,
                                        packet: pkt,
                                    });
                                }
                            }
                            Ok(false) | Err(_) => break,
                        }
                    }
                }
            }
            let _ = ev_tx.send(LanEvent::LinkDisconnected {
                device_id: dev_id_r,
                link_id,
            });
        });
    }
}

async fn read_identity_line<S>(stream: &mut S) -> Result<NetworkPacket, String>
where
    S: tokio::io::AsyncRead + Unpin,
{
    let mut buf = Vec::with_capacity(1024);
    let mut byte = [0u8; 1];
    loop {
        let n = stream
            .read(&mut byte)
            .await
            .map_err(|e| format!("read error: {e}"))?;
        if n == 0 {
            return Err("EOF before identity newline".into());
        }
        buf.push(byte[0]);
        if byte[0] == b'\n' {
            break;
        }
        if buf.len() > MAX_IDENTITY_PACKET_SIZE {
            return Err("identity packet too large".into());
        }
    }
    let pkt = NetworkPacket::unserialize(&buf)?;
    if !is_valid_identity_packet(&pkt) {
        return Err("invalid identity packet".into());
    }
    Ok(pkt)
}

async fn read_packet_line<R>(reader: &mut BufReader<R>, buf: &mut Vec<u8>) -> Result<bool, ()>
where
    R: tokio::io::AsyncRead + Unpin,
{
    buf.clear();
    let n = reader.read_until(b'\n', buf).await.map_err(|_| ())?;
    if n == 0 {
        return Ok(false);
    }
    if buf.len() > MAX_PACKET_SIZE {
        buf.clear();
        return Err(());
    }
    Ok(true)
}

pub async fn download_payload_bytes(
    identity: &DeviceIdentity,
    peer_ip: IpAddr,
    port: u16,
    device_id: &str,
    pinned_cert: Option<Vec<u8>>,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    let stream = tokio::time::timeout(
        Duration::from_secs(10),
        TcpStream::connect(SocketAddr::new(peer_ip, port)),
    )
    .await
    .map_err(|_| "payload connect timeout".to_string())?
    .map_err(|e| format!("payload connect error: {e}"))?;

    let cfg = build_client_config(identity, device_id, pinned_cert)?;
    let connector = TlsConnector::from(cfg);
    let sn = rustls::pki_types::ServerName::try_from("kdeconnect.local")
        .map_err(|e| e.to_string())?;
    let mut tls = tokio::time::timeout(Duration::from_secs(10), connector.connect(sn, stream))
        .await
        .map_err(|_| "payload tls timeout".to_string())?
        .map_err(|e| format!("payload tls error: {e}"))?;

    let mut out = Vec::new();
    let mut chunk = [0u8; 16384];
    loop {
        let n = tls
            .read(&mut chunk)
            .await
            .map_err(|e| format!("payload read error: {e}"))?;
        if n == 0 {
            break;
        }
        if out.len() + n > max_bytes {
            return Err("payload exceeded max_bytes".into());
        }
        out.extend_from_slice(&chunk[..n]);
    }
    Ok(out)
}

pub async fn download_payload_to_file(
    identity: &DeviceIdentity,
    peer_ip: IpAddr,
    port: u16,
    device_id: &str,
    pinned_cert: Option<Vec<u8>>,
    dest_path: &std::path::Path,
) -> Result<u64, String> {
    let stream = tokio::time::timeout(
        Duration::from_secs(10),
        TcpStream::connect(SocketAddr::new(peer_ip, port)),
    )
    .await
    .map_err(|_| "payload connect timeout".to_string())?
    .map_err(|e| format!("payload connect error: {e}"))?;

    let cfg = build_client_config(identity, device_id, pinned_cert)?;
    let connector = TlsConnector::from(cfg);
    let sn = rustls::pki_types::ServerName::try_from("kdeconnect.local")
        .map_err(|e| e.to_string())?;
    let mut tls = tokio::time::timeout(Duration::from_secs(10), connector.connect(sn, stream))
        .await
        .map_err(|_| "payload tls timeout".to_string())?
        .map_err(|e| format!("payload tls error: {e}"))?;

    let mut file = tokio::fs::File::create(dest_path)
        .await
        .map_err(|e| format!("create file failed: {e}"))?;
    let mut total: u64 = 0;
    let mut chunk = [0u8; 65536];
    loop {
        let n = tls
            .read(&mut chunk)
            .await
            .map_err(|e| format!("payload read error: {e}"))?;
        if n == 0 {
            break;
        }
        file.write_all(&chunk[..n])
            .await
            .map_err(|e| format!("file write error: {e}"))?;
        total += n as u64;
    }
    file.flush().await.map_err(|e| format!("flush error: {e}"))?;
    Ok(total)
}

pub async fn bind_transfer_listener(bind_addr: IpAddr) -> Result<(TcpListener, u16), String> {
    bind_tcp_range(bind_addr, MIN_TRANSFER_PORT, MAX_TRANSFER_PORT).await
}

pub async fn upload_single_payload(
    listener: &TcpListener,
    identity: &DeviceIdentity,
    device_id: &str,
    pinned_cert: Option<Vec<u8>>,
    file_path: &std::path::Path,
) -> Result<(), String> {
    let (stream, _) = tokio::time::timeout(Duration::from_secs(30), listener.accept())
        .await
        .map_err(|_| "timeout waiting for receiver to connect".to_string())?
        .map_err(|e| format!("accept error: {e}"))?;

    let cfg = build_server_config(identity, device_id, pinned_cert)?;
    let acceptor = TlsAcceptor::from(cfg);
    let mut tls = tokio::time::timeout(Duration::from_secs(10), acceptor.accept(stream))
        .await
        .map_err(|_| "TLS accept timeout".to_string())?
        .map_err(|e| format!("TLS accept error: {e}"))?;

    let mut file = tokio::fs::File::open(file_path)
        .await
        .map_err(|e| format!("open file error: {e}"))?;
    let mut buf = vec![0u8; 65536];
    loop {
        let n = file
            .read(&mut buf)
            .await
            .map_err(|e| format!("read file error: {e}"))?;
        if n == 0 {
            break;
        }
        tls.write_all(&buf[..n])
            .await
            .map_err(|e| format!("TLS write error: {e}"))?;
    }
    tls.flush().await.map_err(|e| format!("TLS flush error: {e}"))?;
    let _ = tls.shutdown().await;
    Ok(())
}

async fn bind_tcp_range(
    bind_ip: IpAddr,
    min_port: u16,
    max_port: u16,
) -> Result<(TcpListener, u16), String> {
    for port in min_port..=max_port {
        if let Ok(listener) = TcpListener::bind(SocketAddr::new(bind_ip, port)).await {
            return Ok((listener, port));
        }
    }
    Err(format!("no free TCP port in range {min_port}-{max_port}"))
}

fn configure_tcp_keepalive(stream: &TcpStream) {
    let fd = stream.as_raw_fd();
    let on: libc::c_int = 1;
    let idle: libc::c_int = 30;
    let intvl: libc::c_int = 10;
    let cnt: libc::c_int = 3;
    unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_KEEPALIVE,
            &on as *const _ as *const libc::c_void,
            std::mem::size_of_val(&on) as libc::socklen_t,
        );
        libc::setsockopt(
            fd,
            libc::IPPROTO_TCP,
            libc::TCP_KEEPIDLE,
            &idle as *const _ as *const libc::c_void,
            std::mem::size_of_val(&idle) as libc::socklen_t,
        );
        libc::setsockopt(
            fd,
            libc::IPPROTO_TCP,
            libc::TCP_KEEPINTVL,
            &intvl as *const _ as *const libc::c_void,
            std::mem::size_of_val(&intvl) as libc::socklen_t,
        );
        libc::setsockopt(
            fd,
            libc::IPPROTO_TCP,
            libc::TCP_KEEPCNT,
            &cnt as *const _ as *const libc::c_void,
            std::mem::size_of_val(&cnt) as libc::socklen_t,
        );
    }
}

fn active_ipv4_addresses() -> Vec<(Ipv4Addr, Option<Ipv4Addr>)> {
    let mut out: Vec<(Ipv4Addr, Option<Ipv4Addr>)> = Vec::new();
    let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") else {
        return out;
    };
    let fd = sock.as_raw_fd();
    let mut buf = vec![0u8; 8192];
    #[repr(C)]
    struct IfConfRaw {
        ifc_len: libc::c_int,
        ifc_buf: *mut libc::c_char,
    }
    let mut ifc = IfConfRaw {
        ifc_len: buf.len() as libc::c_int,
        ifc_buf: buf.as_mut_ptr() as *mut libc::c_char,
    };
    let rc = unsafe { libc::ioctl(fd, libc::SIOCGIFCONF as _, &mut ifc) };
    if rc < 0 || ifc.ifc_len <= 0 {
        return out;
    }
    let count = (ifc.ifc_len as usize) / std::mem::size_of::<libc::ifreq>();
    let ifreqs =
        unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const libc::ifreq, count) };
    for req in ifreqs {
        let mut flags_req: libc::ifreq = unsafe { std::mem::zeroed() };
        flags_req.ifr_name = req.ifr_name;
        if unsafe { libc::ioctl(fd, libc::SIOCGIFFLAGS as _, &mut flags_req) } < 0 {
            continue;
        }
        let flags = unsafe { flags_req.ifr_ifru.ifru_flags } as i32;
        if (flags & libc::IFF_UP) == 0
            || (flags & libc::IFF_RUNNING) == 0
            || (flags & libc::IFF_LOOPBACK) != 0
        {
            continue;
        }
        let sa = unsafe { req.ifr_ifru.ifru_addr };
        if sa.sa_family as i32 == libc::AF_INET {
            let sin: libc::sockaddr_in = unsafe { std::mem::transmute(sa) };
            let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
            if !ip.is_loopback() && !out.iter().any(|(a, _)| *a == ip) {
                let mut bcast_opt = None;
                if (flags & libc::IFF_BROADCAST) != 0 {
                    let mut brd_req: libc::ifreq = unsafe { std::mem::zeroed() };
                    brd_req.ifr_name = req.ifr_name;
                    if unsafe { libc::ioctl(fd, libc::SIOCGIFBRDADDR as _, &mut brd_req) } >= 0 {
                        let brd_sa = unsafe { brd_req.ifr_ifru.ifru_broadaddr };
                        if brd_sa.sa_family as i32 == libc::AF_INET {
                            let brd_sin: libc::sockaddr_in = unsafe { std::mem::transmute(brd_sa) };
                            let bcast = Ipv4Addr::from(u32::from_be(brd_sin.sin_addr.s_addr));
                            if !bcast.is_unspecified() {
                                bcast_opt = Some(bcast);
                            }
                        }
                    }
                }
                out.push((ip, bcast_opt));
            }
        }
    }
    out
}
