//! LocalSend v2 LAN / Tailscale 通信エンジン (GTK 非依存)。

use crate::core::{
    sort_devices, uri_to_path, validate_direct_host, validate_direct_port, Device, Payload,
    PayloadKind,
};
use rand::RngCore;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, ServerConfig, ServerConnection, SignatureScheme, StreamOwned};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub const API: &str = "/api/localsend/v2/";
pub const MULTICAST: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 167);
pub const PORT: u16 = 53317;
const MAX_JSON: usize = 1024 * 1024;
const MAX_FILES: usize = 256;
pub const APPROVAL_TIMEOUT: Duration = Duration::from_secs(90);
const SESSION_TIMEOUT: Duration = Duration::from_secs(300);
const PEER_TTL: Duration = Duration::from_secs(60);
const IO_TIMEOUT: Duration = Duration::from_secs(30);
const BLOCK: usize = 65536;
const MAX_SERVER_CONNS: usize = 16;
const MAX_BG_JOBS: usize = 8;

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct IncomingFile {
    pub id: String,
    pub name: String,
    pub size: u64,
    pub file_type: String,
    pub preview: Option<String>,
    pub sha256: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ReceiveRequest {
    pub sender: String,
    pub files: Vec<IncomingFile>,
    pub total_size: u64,
}

#[allow(dead_code)]
pub enum LocalSendEvent {
    DevicesChanged(Vec<Device>),
    Status(String),
    Received(String),
    Error(String),
    ReceivePrompt {
        request: ReceiveRequest,
        respond: mpsc::Sender<bool>,
    },
    ShareDone {
        device_id: String,
        ok: bool,
        message: String,
    },
    DirectDone {
        id: u64,
        ok: bool,
        message: String,
    },
}

#[derive(Debug, Clone)]
struct Peer {
    alias: String,
    fingerprint: String,
    protocol: String,
    port: u16,
    host: String,
    device_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeviceInfo {
    alias: String,
    version: String,
    device_model: String,
    device_type: String,
    fingerprint: String,
    port: u16,
    protocol: String,
    download: bool,
}

#[derive(Debug)]
struct ProtocolError {
    status: u16,
    message: String,
}

impl ProtocolError {
    fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }
}

struct ReceiveSession {
    id: String,
    host: String,
    request: ReceiveRequest,
    tokens: HashMap<String, String>,
    approved: bool,
    cancelled: bool,
    expires: Instant,
    used: HashSet<String>,
    active: HashSet<String>,
}

struct ApprovalWaiter {
    decision: Mutex<Option<bool>>,
    cvar: Condvar,
}

fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut buf);
    hex::encode(buf)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn sanitize_incoming_name(value: &str) -> Result<String, String> {
    if value.is_empty() || value.len() > 4096 {
        return Err("ファイル名が不正です".into());
    }
    if value.contains('\\')
        || value.starts_with('/')
        || (value.len() >= 2 && value.as_bytes()[0].is_ascii_alphabetic() && value.as_bytes()[1] == b':')
    {
        return Err("絶対パスは受信できません".into());
    }
    if value.chars().any(|c| (c as u32) < 32)
        || value.split('/').any(|p| p.is_empty() || p == "." || p == "..")
    {
        return Err("安全でないファイル名です".into());
    }
    let leaf = value.rsplit('/').next().unwrap_or(value);
    if leaf.len() > 240 {
        return Err("ファイル名が長すぎます".into());
    }
    Ok(leaf.to_string())
}

fn parse_incoming_files(val: Option<&Value>) -> Result<Vec<IncomingFile>, ProtocolError> {
    let Some(map) = val.and_then(Value::as_object) else {
        return Err(ProtocolError::new(400, "ファイルの一覧が不正です"));
    };
    if map.is_empty() || map.len() > MAX_FILES {
        return Err(ProtocolError::new(400, "ファイルの一覧が不正です"));
    }
    let mut out = Vec::with_capacity(map.len());
    for (fid, item) in map {
        if fid.is_empty() || fid.len() > 256 {
            return Err(ProtocolError::new(400, "ファイルの識別子が不正です"));
        }
        let Some(obj) = item.as_object() else {
            return Err(ProtocolError::new(400, "ファイルの識別子が不正です"));
        };
        if let Some(id_val) = obj.get("id") {
            if id_val.as_str() != Some(fid.as_str()) {
                return Err(ProtocolError::new(400, "ファイルの識別子が一致しません"));
            }
        }
        let raw_name = obj
            .get("fileName")
            .and_then(Value::as_str)
            .ok_or_else(|| ProtocolError::new(400, "ファイル名が不正です"))?;
        let name = sanitize_incoming_name(raw_name).map_err(|m| ProtocolError::new(400, m))?;
        let size = obj
            .get("size")
            .and_then(Value::as_u64)
            .filter(|&s| s <= i64::MAX as u64)
            .ok_or_else(|| ProtocolError::new(400, "ファイルサイズが不正です"))?;
        let file_type = match obj.get("fileType") {
            None | Some(Value::Null) => "application/octet-stream".to_string(),
            Some(Value::String(s)) if s.len() <= 256 => s.clone(),
            _ => return Err(ProtocolError::new(400, "ファイル形式が不正です")),
        };
        let preview = match obj.get("preview") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s.len() <= 65536 => Some(s.clone()),
            _ => return Err(ProtocolError::new(400, "プレビューが大きすぎます")),
        };
        let sha256 = match obj.get("sha256") {
            None | Some(Value::Null) => None,
            Some(Value::String(s))
                if s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()) =>
            {
                Some(s.to_ascii_lowercase())
            }
            _ => return Err(ProtocolError::new(400, "チェックサムが不正です")),
        };
        out.push(IncomingFile {
            id: fid.clone(),
            name,
            size,
            file_type,
            preview,
            sha256,
        });
    }
    Ok(out)
}

fn parse_peer(data: Option<&Value>, host: &str) -> Result<Peer, ProtocolError> {
    let ip: Ipv4Addr = host
        .parse()
        .map_err(|_| ProtocolError::new(400, "IPv4 アドレスが不正です"))?;
    if ip.is_multicast() || ip.is_unspecified() {
        return Err(ProtocolError::new(400, "送信元アドレスが不正です"));
    }
    let Some(obj) = data.and_then(Value::as_object) else {
        return Err(ProtocolError::new(400, "端末情報が不正です"));
    };
    let alias = obj
        .get("alias")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .ok_or_else(|| ProtocolError::new(400, "端末名が不正です"))?;
    let fingerprint = obj
        .get("fingerprint")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .ok_or_else(|| ProtocolError::new(400, "端末の識別情報が不正です"))?;
    let protocol = match obj.get("protocol") {
        None | Some(Value::Null) => "https",
        Some(Value::String(s)) if s == "http" || s == "https" => s.as_str(),
        _ => return Err(ProtocolError::new(400, "端末の接続先が不正です")),
    };
    let port = match obj.get("port") {
        None | Some(Value::Null) => PORT,
        Some(v) => {
            let p = v
                .as_u64()
                .filter(|&p| (1..=65535).contains(&p))
                .ok_or_else(|| ProtocolError::new(400, "端末の接続先が不正です"))?;
            p as u16
        }
    };
    if protocol == "https"
        && (fingerprint.len() != 64 || !fingerprint.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(ProtocolError::new(400, "証明書の識別情報が不正です"));
    }
    let version = match obj.get("version") {
        None | Some(Value::Null) => "2.0",
        Some(Value::String(s)) => s.as_str(),
        _ => return Err(ProtocolError::new(400, "LocalSend v2 の端末ではありません")),
    };
    if version.split('.').next() != Some("2") {
        return Err(ProtocolError::new(400, "LocalSend v2 の端末ではありません"));
    }
    let device_type = match obj.get("deviceType").and_then(Value::as_str) {
        Some(t @ ("desktop" | "mobile" | "tablet" | "headless" | "web")) => t.to_string(),
        _ => "desktop".to_string(),
    };
    Ok(Peer {
        alias: alias.to_string(),
        fingerprint: if protocol == "https" {
            fingerprint.to_ascii_uppercase()
        } else {
            fingerprint.to_string()
        },
        protocol: protocol.to_string(),
        port,
        host: ip.to_string(),
        device_type,
    })
}

fn install_private_file(path: &Path, value: &[u8]) -> io::Result<()> {
    let fname = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let temp = path.with_file_name(format!(".{fname}.{}", random_hex(12)));
    let res = (|| -> io::Result<()> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(libc::O_NOFOLLOW)
            .mode(0o600)
            .open(&temp)?;
        f.write_all(value)?;
        f.sync_all()?;
        match fs::hard_link(&temp, path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            Err(e) => Err(e),
        }
    })();
    let _ = fs::remove_file(&temp);
    res
}

fn load_or_create_identity(
    state_dir: &Path,
) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>, String), String> {
    fs::create_dir_all(state_dir).map_err(|e| e.to_string())?;
    let _ = fs::set_permissions(state_dir, fs::Permissions::from_mode(0o700));
    let cert_file = state_dir.join("certificate.pem");
    let key_file = state_dir.join("private-key.pem");

    if !cert_file.exists() || !key_file.exists() {
        let mut params = rcgen::CertificateParams::new(Vec::<String>::new())
            .map_err(|e| e.to_string())?;
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "AirDrop LocalSend");
        let key_pair = rcgen::KeyPair::generate().map_err(|e| e.to_string())?;
        let cert = params.self_signed(&key_pair).map_err(|e| e.to_string())?;
        install_private_file(&key_file, key_pair.serialize_pem().as_bytes())
            .map_err(|e| e.to_string())?;
        install_private_file(&cert_file, cert.pem().as_bytes()).map_err(|e| e.to_string())?;
    }
    let _ = fs::set_permissions(&key_file, fs::Permissions::from_mode(0o600));

    let cert_bytes = fs::read(&cert_file).map_err(|e| e.to_string())?;
    let key_bytes = fs::read(&key_file).map_err(|e| e.to_string())?;

    let mut cert_reader = io::Cursor::new(&cert_bytes);
    let certs: Vec<CertificateDer<'static>> = rustls_pemfile::certs(&mut cert_reader)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("証明書の読み込み失敗: {e}"))?;
    if certs.is_empty() {
        return Err("証明書が空です".into());
    }
    let mut key_reader = io::Cursor::new(&key_bytes);
    let key = rustls_pemfile::private_key(&mut key_reader)
        .map_err(|e| format!("秘密鍵の読み込み失敗: {e}"))?
        .ok_or_else(|| "秘密鍵が見つかりません".to_string())?;

    let mut hasher = Sha256::new();
    hasher.update(certs[0].as_ref());
    let fp = hex::encode_upper(hasher.finalize());
    Ok((certs, key, fp))
}

#[derive(Debug)]
struct FingerprintVerifier {
    expected: Option<String>,
    captured: Arc<Mutex<Option<String>>>,
}

impl ServerCertVerifier for FingerprintVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let mut hasher = Sha256::new();
        hasher.update(end_entity.as_ref());
        let actual = hex::encode_upper(hasher.finalize());
        *self.captured.lock().unwrap() = Some(actual.clone());
        if let Some(ref exp) = self.expected {
            if !constant_time_eq(actual.as_bytes(), exp.as_bytes()) {
                return Err(rustls::Error::General(
                    "相手の証明書が変わりました。端末の一覧を更新してください".into(),
                ));
            }
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

struct SharedState {
    receiving: bool,
    running: bool,
    error: String,
    port: u16,
    fingerprint: String,
    certs: Vec<CertificateDer<'static>>,
    key_der: Vec<u8>,
    peers: HashMap<String, (Peer, Instant)>,
    session: Option<Arc<Mutex<ReceiveSession>>>,
    sending: HashSet<String>,
    registering: HashSet<String>,
    direct_targets: HashMap<(String, u16, String), Peer>,
    direct_busy: HashSet<(String, u16, String)>,
    direct_peers: HashSet<String>,
}

struct Inner {
    state_dir: PathBuf,
    download_dir: PathBuf,
    tx: mpsc::Sender<LocalSendEvent>,
    stop: AtomicBool,
    active_conns: AtomicUsize,
    active_jobs: AtomicUsize,
    state: Mutex<SharedState>,
    udp: Mutex<Option<UdpSocket>>,
}

#[derive(Clone)]
pub struct LocalSendClient {
    inner: Arc<Inner>,
}

impl LocalSendClient {
    pub fn new(
        tx: mpsc::Sender<LocalSendEvent>,
        state_dir: PathBuf,
        download_dir: PathBuf,
    ) -> Self {
        let _ = rustls::crypto::ring::default_provider().install_default();
        Self {
            inner: Arc::new(Inner {
                state_dir,
                download_dir,
                tx,
                stop: AtomicBool::new(false),
                active_conns: AtomicUsize::new(0),
                active_jobs: AtomicUsize::new(0),
                state: Mutex::new(SharedState {
                    receiving: true,
                    running: false,
                    error: String::new(),
                    port: PORT,
                    fingerprint: String::new(),
                    certs: Vec::new(),
                    key_der: Vec::new(),
                    peers: HashMap::new(),
                    session: None,
                    sending: HashSet::new(),
                    registering: HashSet::new(),
                    direct_targets: HashMap::new(),
                    direct_busy: HashSet::new(),
                    direct_peers: HashSet::new(),
                }),
                udp: Mutex::new(None),
            }),
        }
    }

    pub fn download_dir(&self) -> &Path {
        &self.inner.download_dir
    }

    pub fn is_running(&self) -> bool {
        self.inner.state.lock().unwrap().running
    }

    pub fn is_receiving(&self) -> bool {
        self.inner.state.lock().unwrap().receiving
    }

    pub fn error_message(&self) -> String {
        self.inner.state.lock().unwrap().error.clone()
    }

    fn info(&self) -> DeviceInfo {
        let st = self.inner.state.lock().unwrap();
        let host = hostname_short();
        DeviceInfo {
            alias: format!("{host} AirDrop"),
            version: "2.2".into(),
            device_model: "Ringo AirDrop".into(),
            device_type: "desktop".into(),
            fingerprint: st.fingerprint.clone(),
            port: st.port,
            protocol: "https".into(),
            download: false,
        }
    }

    fn devices_snapshot(&self) -> Vec<Device> {
        let st = self.inner.state.lock().unwrap();
        let now = Instant::now();
        let list: Vec<Device> = st
            .peers
            .iter()
            .filter(|(_, (_, seen))| now.duration_since(*seen) < PEER_TTL)
            .map(|(fp, (p, _))| Device {
                id: format!("localsend:{fp}"),
                name: p.alias.clone(),
                device_type: if p.device_type == "mobile" {
                    "phone".into()
                } else {
                    p.device_type.clone()
                },
                reachable: true,
                paired: true,
                pair_requested: false,
                pair_requested_by_peer: false,
                verification_key: String::new(),
                share_enabled: true,
                share_loaded: true,
                battery: None,
                charging: false,
            })
            .collect();
        sort_devices(list)
    }

    fn emit(&self, ev: LocalSendEvent) {
        if !self.inner.stop.load(Ordering::Relaxed) {
            let _ = self.inner.tx.send(ev);
        }
    }

    pub fn set_receiving(&self, enabled: bool) {
        {
            let mut st = self.inner.state.lock().unwrap();
            st.receiving = enabled;
            if !enabled {
                if let Some(sess) = st.session.take() {
                    sess.lock().unwrap().cancelled = true;
                }
            }
        }
        let msg = if enabled {
            "LocalSend で受信できます（AirDrop が動いている間）"
        } else {
            "LocalSend の受信はオフです"
        };
        self.emit(LocalSendEvent::Status(msg.into()));
    }

    pub fn start(&self) {
        if self.inner.stop.load(Ordering::Relaxed) {
            return;
        }
        {
            let st = self.inner.state.lock().unwrap();
            if st.running {
                return;
            }
        }

        let (certs, key, fp) = match load_or_create_identity(&self.inner.state_dir) {
            Ok(v) => v,
            Err(err) => {
                let msg = format!("LocalSend を開始できません: {err}");
                self.inner.state.lock().unwrap().error = msg.clone();
                self.emit(LocalSendEvent::Error(msg));
                return;
            }
        };
        let key_der = key.secret_der().to_vec();
        let key_clone = PrivateKeyDer::try_from(key_der.clone()).unwrap();

        let server_cfg = match ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(certs.clone(), key_clone)
        {
            Ok(c) => Arc::new(c),
            Err(err) => {
                let msg = format!("LocalSend を開始できません: {err}");
                self.inner.state.lock().unwrap().error = msg.clone();
                self.emit(LocalSendEvent::Error(msg));
                return;
            }
        };

        let listener = match TcpListener::bind(("0.0.0.0", PORT)) {
            Ok(l) => l,
            Err(err) => {
                let msg = if err.raw_os_error() == Some(libc::EADDRINUSE) {
                    "LocalSend のポートを使用中です。単独版の LocalSend を終了して端末の一覧を更新してください。".to_string()
                } else {
                    format!("LocalSend を開始できません: {err}")
                };
                self.inner.state.lock().unwrap().error = msg.clone();
                self.emit(LocalSendEvent::Error(msg));
                return;
            }
        };
        let _ = listener.set_nonblocking(true);
        let actual_port = listener.local_addr().map(|a| a.port()).unwrap_or(PORT);

        {
            let mut st = self.inner.state.lock().unwrap();
            st.certs = certs;
            st.key_der = key_der;
            st.fingerprint = fp;
            st.port = actual_port;
            st.running = true;
            st.error.clear();
        }

        // HTTPS サーバー accept ループ
        let client_srv = self.clone();
        thread::spawn(move || {
            client_srv.serve_loop(listener, server_cfg);
        });

        self.open_discovery();

        // UDP 探索 + メンテナンスループ
        let client_maint = self.clone();
        thread::spawn(move || {
            client_maint.maintenance_loop();
        });

        let err = self.error_message();
        let status = if err.is_empty() {
            "LocalSend で受信できます（AirDrop が動いている間）".into()
        } else {
            err
        };
        self.emit(LocalSendEvent::Status(status));
    }

    fn open_discovery(&self) {
        let mut udp_guard = self.inner.udp.lock().unwrap();
        if udp_guard.is_some() || self.inner.stop.load(Ordering::Relaxed) {
            return;
        }
        let res = (|| -> io::Result<UdpSocket> {
            let sock = UdpSocket::bind(("0.0.0.0", PORT))?;
            sock.join_multicast_v4(&MULTICAST, &Ipv4Addr::UNSPECIFIED)?;
            sock.set_multicast_ttl_v4(1)?;
            sock.set_read_timeout(Some(Duration::from_secs(1)))?;
            Ok(sock)
        })();
        match res {
            Ok(sock) => {
                *udp_guard = Some(sock);
                self.inner.state.lock().unwrap().error.clear();
            }
            Err(_) => {
                self.inner.state.lock().unwrap().error =
                    "LocalSend の端末探索を開始できません。ネットワークを確認して一覧を更新してください。".into();
            }
        }
    }

    pub fn stop(&self) {
        self.inner.stop.store(true, Ordering::Relaxed);
        {
            let mut st = self.inner.state.lock().unwrap();
            st.running = false;
            if let Some(sess) = st.session.take() {
                sess.lock().unwrap().cancelled = true;
            }
        }
        *self.inner.udp.lock().unwrap() = None;
    }

    pub fn refresh(&self) {
        if !self.is_running() {
            return;
        }
        if self.inner.udp.lock().unwrap().is_none() {
            self.open_discovery();
            let err = self.error_message();
            self.emit(LocalSendEvent::Status(if err.is_empty() {
                "LocalSend の端末探索を再開しました".into()
            } else {
                err
            }));
        }
        self.announce(true);
        self.refresh_direct();
        self.expire();
        self.emit(LocalSendEvent::DevicesChanged(self.devices_snapshot()));
    }

    fn expire(&self) {
        let removed;
        {
            let mut st = self.inner.state.lock().unwrap();
            let now = Instant::now();
            if let Some(ref sess_arc) = st.session {
                let mut sess = sess_arc.lock().unwrap();
                if sess.expires < now {
                    sess.cancelled = true;
                    drop(sess);
                    st.session = None;
                }
            }
            let before = st.peers.len();
            st.peers
                .retain(|_, (_, seen)| now.duration_since(*seen) < PEER_TTL);
            removed = st.peers.len() != before;
        }
        if removed {
            self.emit(LocalSendEvent::DevicesChanged(self.devices_snapshot()));
        }
    }

    fn remember(&self, data: &Value, host: &str, direct: bool) -> Option<String> {
        let peer = parse_peer(Some(data), host).ok()?;
        let fp = peer.fingerprint.clone();
        {
            let mut st = self.inner.state.lock().unwrap();
            if fp == st.fingerprint || self.inner.stop.load(Ordering::Relaxed) {
                return None;
            }
            if !direct && st.direct_peers.contains(&fp) {
                return None;
            }
            if direct {
                st.direct_peers.insert(fp.clone());
            }
            if !st.peers.contains_key(&fp) && st.peers.len() >= 256 {
                return None;
            }
            st.peers.insert(fp.clone(), (peer, Instant::now()));
        }
        self.emit(LocalSendEvent::DevicesChanged(self.devices_snapshot()));
        Some(format!("localsend:{fp}"))
    }

    fn spawn_job(&self, f: impl FnOnce() + Send + 'static) -> bool {
        if self.inner.stop.load(Ordering::Relaxed) {
            return false;
        }
        let prev = self.inner.active_jobs.fetch_add(1, Ordering::AcqRel);
        if prev >= MAX_BG_JOBS {
            self.inner.active_jobs.fetch_sub(1, Ordering::AcqRel);
            return false;
        }
        let inner = Arc::clone(&self.inner);
        thread::spawn(move || {
            f();
            inner.active_jobs.fetch_sub(1, Ordering::AcqRel);
        });
        true
    }

    fn announce(&self, announce: bool) {
        let info = self.info();
        let mut val = serde_json::to_value(&info).unwrap_or(json!({}));
        if let Some(obj) = val.as_object_mut() {
            obj.insert("announce".into(), Value::Bool(announce));
        }
        if let Ok(bytes) = serde_json::to_vec(&val) {
            if let Some(ref udp) = *self.inner.udp.lock().unwrap() {
                let _ = udp.send_to(&bytes, (MULTICAST, PORT));
            }
        }
    }

    fn maintenance_loop(&self) {
        let mut next_announce = Instant::now();
        let mut buf = [0u8; 8193];
        while !self.inner.stop.load(Ordering::Relaxed) {
            let now = Instant::now();
            self.expire();
            if now >= next_announce {
                self.announce(true);
                self.refresh_direct();
                next_announce = now + Duration::from_secs(15);
            }
            let recv_res = {
                let guard = self.inner.udp.lock().unwrap();
                match guard.as_ref() {
                    Some(sock) => Some(sock.recv_from(&mut buf)),
                    None => None,
                }
            };
            let Some(res) = recv_res else {
                thread::sleep(Duration::from_secs(1));
                continue;
            };
            let Ok((n, addr)) = res else {
                continue;
            };
            if n > 8192 {
                continue;
            }
            let host = match addr {
                SocketAddr::V4(v4) => v4.ip().to_string(),
                SocketAddr::V6(_) => continue,
            };
            let Ok(data) = serde_json::from_slice::<Value>(&buf[..n]) else {
                continue;
            };
            let Ok(peer) = parse_peer(Some(&data), &host) else {
                continue;
            };
            if self.remember(&data, &host, false).is_some()
                && data.get("announce").and_then(Value::as_bool) == Some(true)
            {
                let key = peer.fingerprint.clone();
                {
                    let mut st = self.inner.state.lock().unwrap();
                    if !st.registering.insert(key.clone()) {
                        continue;
                    }
                }
                let client = self.clone();
                if !self.spawn_job(move || {
                    client.register_peer(peer);
                }) {
                    self.inner.state.lock().unwrap().registering.remove(&key);
                }
            }
        }
    }

    fn register_peer(&self, peer: Peer) {
        let key = peer.fingerprint.clone();
        let body = serde_json::to_vec(&self.info()).unwrap_or_default();
        let res = self.http_post(
            &peer,
            "register",
            "application/json",
            BodySource::Bytes(&body),
            body.len() as u64,
            Duration::from_secs(5),
        );
        match res {
            Ok((200, mut val)) => {
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("port".into(), json!(peer.port));
                    obj.insert("protocol".into(), json!(peer.protocol));
                }
                if let Ok(reg) = parse_peer(Some(&val), &peer.host) {
                    if reg.fingerprint == peer.fingerprint {
                        self.remember(&val, &peer.host, false);
                    }
                }
            }
            _ => {
                self.announce(false);
            }
        }
        self.inner.state.lock().unwrap().registering.remove(&key);
    }

    fn serve_loop(&self, listener: TcpListener, server_cfg: Arc<ServerConfig>) {
        while !self.inner.stop.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, addr)) => {
                    let prev = self.inner.active_conns.fetch_add(1, Ordering::AcqRel);
                    if prev >= MAX_SERVER_CONNS {
                        self.inner.active_conns.fetch_sub(1, Ordering::AcqRel);
                        drop(stream);
                        continue;
                    }
                    let client = self.clone();
                    let cfg = Arc::clone(&server_cfg);
                    thread::spawn(move || {
                        client.handle_connection(stream, addr, cfg);
                        client.inner.active_conns.fetch_sub(1, Ordering::AcqRel);
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(50));
                }
                Err(_) => {
                    thread::sleep(Duration::from_millis(100));
                }
            }
        }
    }

    fn handle_connection(&self, stream: TcpStream, addr: SocketAddr, cfg: Arc<ServerConfig>) {
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
        let host = match addr {
            SocketAddr::V4(v4) => v4.ip().to_string(),
            SocketAddr::V6(_) => return,
        };
        let Ok(conn) = ServerConnection::new(cfg) else {
            return;
        };
        let tls = StreamOwned::new(conn, stream);
        let mut reader = BufReader::new(tls);

        let mut req_line = String::new();
        if reader.read_line(&mut req_line).unwrap_or(0) == 0 || req_line.len() > 8192 {
            return;
        }
        let mut parts = req_line.trim_end_matches(['\r', '\n']).split_whitespace();
        let method = parts.next().unwrap_or("");
        let target = parts.next().unwrap_or("");

        let mut headers: HashMap<String, Vec<String>> = HashMap::new();
        let mut header_count = 0usize;
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
            if line == "\r\n" || line == "\n" {
                break;
            }
            header_count += 1;
            if header_count > 128 || line.len() > 8192 {
                let _ = write_json_reply(reader.get_mut(), 400, &json!({"message": "ヘッダーが不正です"}));
                return;
            }
            if let Some((k, v)) = line.split_once(':') {
                headers
                    .entry(k.trim().to_ascii_lowercase())
                    .or_default()
                    .push(v.trim().to_string());
            }
        }

        let result = self.dispatch_http(method, target, &headers, &mut reader, &host);
        match result {
            Ok(val) => {
                let _ = write_json_reply(reader.get_mut(), 200, &val);
            }
            Err(err) => {
                let _ = write_json_reply(reader.get_mut(), err.status, &json!({"message": err.message}));
            }
        }
    }

    fn dispatch_http<R: BufRead>(
        &self,
        method: &str,
        target: &str,
        headers: &HashMap<String, Vec<String>>,
        reader: &mut R,
        host: &str,
    ) -> Result<Value, ProtocolError> {
        if target.len() > 8192 {
            return Err(ProtocolError::new(414, "要求が長すぎます"));
        }
        let (path_only, query_str) = target.split_once('?').unwrap_or((target, ""));
        let endpoint = path_only.strip_prefix(API).unwrap_or("");

        if method == "GET" && endpoint == "info" {
            return Ok(serde_json::to_value(self.info()).unwrap_or(json!({})));
        }
        if method == "POST" && endpoint == "register" {
            let data = read_json_body(headers, reader)?;
            let _ = self.remember(&data, host, false);
            return Ok(serde_json::to_value(self.info()).unwrap_or(json!({})));
        }
        if method == "POST" && endpoint == "prepare-upload" {
            let data = read_json_body(headers, reader)?;
            return self.handle_prepare(&data, host);
        }
        if method == "POST" && (endpoint == "upload" || endpoint == "cancel") {
            let query = parse_query_strict(query_str)?;
            let sid = require_query(&query, "sessionId")?;
            if endpoint == "cancel" {
                self.handle_cancel(&sid, host)?;
            } else {
                let fid = require_query(&query, "fileId")?;
                let token = require_query(&query, "token")?;
                self.handle_upload(headers, reader, host, &sid, &fid, &token)?;
            }
            return Ok(json!({}));
        }
        Err(ProtocolError::new(404, "見つかりません"))
    }

    fn handle_prepare(&self, data: &Value, host: &str) -> Result<Value, ProtocolError> {
        let info = parse_peer(data.get("info"), host)?;
        let files = parse_incoming_files(data.get("files"))?;
        let total_size: u64 = files.iter().map(|f| f.size).sum();
        let request = ReceiveRequest {
            sender: info.alias,
            files: files.clone(),
            total_size,
        };
        self.expire();

        let tokens: HashMap<String, String> = files
            .iter()
            .map(|f| (f.id.clone(), random_hex(24)))
            .collect();
        let sid = random_hex(18);
        let session = Arc::new(Mutex::new(ReceiveSession {
            id: sid.clone(),
            host: host.to_string(),
            request: request.clone(),
            tokens: tokens.clone(),
            approved: false,
            cancelled: false,
            expires: Instant::now() + SESSION_TIMEOUT,
            used: HashSet::new(),
            active: HashSet::new(),
        }));

        {
            let mut st = self.inner.state.lock().unwrap();
            if !st.receiving || self.inner.stop.load(Ordering::Relaxed) {
                return Err(ProtocolError::new(403, "受信を受け入れていません"));
            }
            if st.session.is_some() {
                return Err(ProtocolError::new(409, "ほかの転送を処理中です"));
            }
            st.session = Some(Arc::clone(&session));
        }

        let (resp_tx, resp_rx) = mpsc::channel::<bool>();
        let waiter = Arc::new(ApprovalWaiter {
            decision: Mutex::new(None),
            cvar: Condvar::new(),
        });
        let w2 = Arc::clone(&waiter);
        thread::spawn(move || {
            let ans = resp_rx.recv_timeout(APPROVAL_TIMEOUT).unwrap_or(false);
            *w2.decision.lock().unwrap() = Some(ans);
            w2.cvar.notify_all();
        });

        self.emit(LocalSendEvent::ReceivePrompt {
            request,
            respond: resp_tx,
        });

        let accepted = {
            let guard = waiter.decision.lock().unwrap();
            let (guard, _) = waiter
                .cvar
                .wait_timeout_while(guard, APPROVAL_TIMEOUT, |d| {
                    d.is_none()
                        && !session.lock().unwrap().cancelled
                        && !self.inner.stop.load(Ordering::Relaxed)
                })
                .unwrap();
            guard.unwrap_or(false)
        };

        let mut st = self.inner.state.lock().unwrap();
        let mut sess = session.lock().unwrap();
        if !accepted
            || sess.cancelled
            || !st.receiving
            || self.inner.stop.load(Ordering::Relaxed)
        {
            sess.cancelled = true;
            if st
                .session
                .as_ref()
                .is_some_and(|s| Arc::ptr_eq(s, &session))
            {
                st.session = None;
            }
            return Err(ProtocolError::new(
                403,
                "受信を拒否したか、確認の時間を過ぎました",
            ));
        }
        sess.approved = true;
        sess.expires = Instant::now() + SESSION_TIMEOUT;
        Ok(json!({
            "sessionId": sid,
            "files": tokens,
        }))
    }

    fn get_session(&self, sid: &str, host: &str) -> Result<Arc<Mutex<ReceiveSession>>, ProtocolError> {
        self.expire();
        let st = self.inner.state.lock().unwrap();
        let Some(ref sess_arc) = st.session else {
            return Err(ProtocolError::new(403, "転送の許可がありません"));
        };
        let sess = sess_arc.lock().unwrap();
        if sess.id != sid || sess.host != host || sess.cancelled {
            return Err(ProtocolError::new(403, "転送の許可がありません"));
        }
        Ok(Arc::clone(sess_arc))
    }

    fn handle_cancel(&self, sid: &str, host: &str) -> Result<(), ProtocolError> {
        let sess_arc = self.get_session(sid, host)?;
        {
            let mut st = self.inner.state.lock().unwrap();
            sess_arc.lock().unwrap().cancelled = true;
            if st
                .session
                .as_ref()
                .is_some_and(|s| Arc::ptr_eq(s, &sess_arc))
            {
                st.session = None;
            }
        }
        self.emit(LocalSendEvent::Status(
            "LocalSend の受信をキャンセルしました".into(),
        ));
        Ok(())
    }

    fn handle_upload<R: BufRead>(
        &self,
        headers: &HashMap<String, Vec<String>>,
        reader: &mut R,
        host: &str,
        sid: &str,
        fid: &str,
        token: &str,
    ) -> Result<(), ProtocolError> {
        let sess_arc = self.get_session(sid, host)?;
        let item = {
            let mut sess = sess_arc.lock().unwrap();
            let valid_token = sess
                .tokens
                .get(fid)
                .is_some_and(|t| token.is_ascii() && constant_time_eq(t.as_bytes(), token.as_bytes()));
            if !sess.approved
                || !valid_token
                || sess.used.contains(fid)
                || sess.active.contains(fid)
            {
                return Err(ProtocolError::new(403, "ファイルの転送許可がありません"));
            }
            let item = sess
                .request
                .files
                .iter()
                .find(|f| f.id == fid)
                .cloned()
                .ok_or_else(|| ProtocolError::new(403, "ファイルの転送許可がありません"))?;
            sess.active.insert(fid.to_string());
            item
        };

        let temp_name = format!(".airdrop-{}.part", random_hex(16));
        let temp_path = self.inner.download_dir.join(&temp_name);

        let upload_res = (|| -> Result<String, ProtocolError> {
            fs::create_dir_all(&self.inner.download_dir)
                .map_err(|_| ProtocolError::new(500, "保存先を作成できません"))?;

            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .custom_flags(libc::O_NOFOLLOW)
                .mode(0o600)
                .open(&temp_path)
                .map_err(|_| ProtocolError::new(500, "一時ファイルを作成できません"))?;

            let mut hasher = Sha256::new();
            stream_upload_body(headers, reader, item.size, |chunk| {
                {
                    let mut sess = sess_arc.lock().unwrap();
                    if sess.cancelled || self.inner.stop.load(Ordering::Relaxed) {
                        return Err(ProtocolError::new(403, "転送をキャンセルしました"));
                    }
                    sess.expires = Instant::now() + SESSION_TIMEOUT;
                }
                file.write_all(chunk)
                    .map_err(|_| ProtocolError::new(500, "書き込みに失敗しました"))?;
                hasher.update(chunk);
                Ok(())
            })?;
            file.flush()
                .map_err(|_| ProtocolError::new(500, "書き込みに失敗しました"))?;
            drop(file);

            if let Some(ref expected_sha) = item.sha256 {
                let actual = hex::encode(hasher.finalize());
                if !constant_time_eq(actual.as_bytes(), expected_sha.as_bytes()) {
                    return Err(ProtocolError::new(422, "チェックサムが一致しません"));
                }
            }

            let final_name = {
                let mut st = self.inner.state.lock().unwrap();
                let mut sess = sess_arc.lock().unwrap();
                if sess.cancelled || self.inner.stop.load(Ordering::Relaxed) {
                    return Err(ProtocolError::new(403, "転送をキャンセルしました"));
                }
                let chosen = link_unique_file(&self.inner.download_dir, &temp_path, &item.name)?;
                sess.used.insert(fid.to_string());
                if sess.used.len() == sess.tokens.len()
                    && st
                        .session
                        .as_ref()
                        .is_some_and(|s| Arc::ptr_eq(s, &sess_arc))
                {
                    st.session = None;
                }
                chosen
            };
            Ok(final_name)
        })();

        let _ = fs::remove_file(&temp_path);
        sess_arc.lock().unwrap().active.remove(fid);

        match upload_res {
            Ok(final_name) => {
                self.emit(LocalSendEvent::Received(format!(
                    "{final_name} を {} に保存しました",
                    self.inner.download_dir.display()
                )));
                Ok(())
            }
            Err(err) => {
                self.emit(LocalSendEvent::Error(format!(
                    "{} の受信を完了できませんでした: {}",
                    item.name, err.message
                )));
                Err(err)
            }
        }
    }

    fn client_tls_config(
        &self,
        expected_fp: Option<String>,
        captured: Arc<Mutex<Option<String>>>,
    ) -> Result<Arc<ClientConfig>, String> {
        let (certs, key_der) = {
            let st = self.inner.state.lock().unwrap();
            (st.certs.clone(), st.key_der.clone())
        };
        let key = PrivateKeyDer::try_from(key_der).map_err(|e| format!("{e:?}"))?;
        let verifier = Arc::new(FingerprintVerifier {
            expected: expected_fp,
            captured,
        });
        let cfg = ClientConfig::builder()
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_client_auth_cert(certs, key)
            .map_err(|e| e.to_string())?;
        Ok(Arc::new(cfg))
    }

    fn http_post(
        &self,
        peer: &Peer,
        endpoint: &str,
        content_type: &str,
        body: BodySource<'_>,
        size: u64,
        timeout: Duration,
    ) -> Result<(u16, Value), String> {
        let captured = Arc::new(Mutex::new(None));
        self.http_post_raw(
            &peer.host,
            peer.port,
            &peer.protocol,
            Some(peer.fingerprint.clone()),
            captured,
            endpoint,
            content_type,
            body,
            size,
            timeout,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn http_post_raw(
        &self,
        ip: &str,
        port: u16,
        protocol: &str,
        expected_fp: Option<String>,
        captured_fp: Arc<Mutex<Option<String>>>,
        endpoint: &str,
        content_type: &str,
        body: BodySource<'_>,
        size: u64,
        timeout: Duration,
    ) -> Result<(u16, Value), String> {
        let addr: SocketAddr = format!("{ip}:{port}")
            .parse()
            .map_err(|e| format!("接続先が不正です: {e}"))?;
        let tcp = TcpStream::connect_timeout(&addr, timeout).map_err(|e| e.to_string())?;
        let _ = tcp.set_read_timeout(Some(timeout));
        let _ = tcp.set_write_timeout(Some(timeout));

        let req_head = format!(
            "POST {API}{endpoint} HTTP/1.1\r\nHost: {ip}:{port}\r\nContent-Type: {content_type}\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n"
        );

        if protocol == "https" {
            let cfg = self.client_tls_config(expected_fp, captured_fp)?;
            let server_name = ServerName::try_from(ip.to_string())
                .unwrap_or_else(|_| ServerName::try_from("localhost").unwrap());
            let conn = ClientConnection::new(cfg, server_name).map_err(|e| e.to_string())?;
            let mut tls = StreamOwned::new(conn, tcp);
            write_http_request(&mut tls, &req_head, body, &self.inner.stop)?;
            read_http_json_response(&mut tls)
        } else {
            let mut tcp = tcp;
            write_http_request(&mut tcp, &req_head, body, &self.inner.stop)?;
            read_http_json_response(&mut tcp)
        }
    }

    pub fn share(&self, device_id: String, payload: Payload) {
        let fp = device_id.strip_prefix("localsend:").unwrap_or(&device_id).to_string();
        let peer = {
            let mut st = self.inner.state.lock().unwrap();
            let now = Instant::now();
            let entry = st.peers.get(&fp).cloned();
            let Some((peer, seen)) = entry else {
                drop(st);
                self.emit(LocalSendEvent::ShareDone {
                    device_id,
                    ok: false,
                    message: "LocalSend の端末に接続できません".into(),
                });
                return;
            };
            if !st.running || now.duration_since(seen) >= PEER_TTL {
                drop(st);
                self.emit(LocalSendEvent::ShareDone {
                    device_id,
                    ok: false,
                    message: "LocalSend の端末に接続できません".into(),
                });
                return;
            }
            if !st.sending.insert(device_id.clone()) {
                drop(st);
                self.emit(LocalSendEvent::ShareDone {
                    device_id,
                    ok: false,
                    message: "この端末へ送信中です".into(),
                });
                return;
            }
            peer
        };

        let client = self.clone();
        let dev_id_clone = device_id.clone();
        if !self.spawn_job(move || {
            let res = client.share_worker(&peer, &payload);
            client.inner.state.lock().unwrap().sending.remove(&dev_id_clone);
            match res {
                Ok(()) => client.emit(LocalSendEvent::ShareDone {
                    device_id: dev_id_clone,
                    ok: true,
                    message: String::new(),
                }),
                Err(msg) => client.emit(LocalSendEvent::ShareDone {
                    device_id: dev_id_clone,
                    ok: false,
                    message: msg,
                }),
            }
        }) {
            self.inner.state.lock().unwrap().sending.remove(&device_id);
            self.emit(LocalSendEvent::ShareDone {
                device_id,
                ok: false,
                message: "ほかの通信を処理中です。少し待って送信してください".into(),
            });
        }
    }

    fn share_worker(&self, peer: &Peer, payload: &Payload) -> Result<(), String> {
        enum SourceItem {
            File(PathBuf, u64),
            Bytes(Vec<u8>),
        }

        let mut files_json = serde_json::Map::new();
        let mut sources: HashMap<String, SourceItem> = HashMap::new();

        match payload.kind {
            PayloadKind::Files => {
                if payload.uris.is_empty() || payload.uris.len() > MAX_FILES {
                    return Err("送るファイルは 1〜256 個にしてください".into());
                }
                for uri in &payload.uris {
                    let Some(path) = uri_to_path(uri) else {
                        return Err("LocalSend では通常のローカルファイルだけを送れます".into());
                    };
                    if !path.is_file() {
                        return Err("LocalSend では通常のローカルファイルだけを送れます".into());
                    }
                    let size = fs::metadata(&path).map_err(|e| e.to_string())?.len();
                    let raw_name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let name = sanitize_incoming_name(&raw_name)?;
                    let mime = mime_guess::from_path(&path)
                        .first_or_octet_stream()
                        .to_string();
                    let fid = random_hex(12);
                    files_json.insert(
                        fid.clone(),
                        json!({
                            "id": fid,
                            "fileName": name,
                            "size": size,
                            "fileType": mime,
                        }),
                    );
                    sources.insert(fid, SourceItem::File(path, size));
                }
            }
            PayloadKind::Text | PayloadKind::Link => {
                let raw = payload.text.as_bytes().to_vec();
                if raw.len() > 65536 {
                    return Err("送るテキストは 64 KiB 以下にしてください".into());
                }
                let fid = random_hex(12);
                files_json.insert(
                    fid.clone(),
                    json!({
                        "id": fid,
                        "fileName": "message.txt",
                        "size": raw.len(),
                        "fileType": "text/plain",
                        "preview": payload.text,
                    }),
                );
                sources.insert(fid, SourceItem::Bytes(raw));
            }
        }

        let prep_body = serde_json::to_vec(&json!({
            "info": self.info(),
            "files": files_json,
        }))
        .map_err(|e| e.to_string())?;

        let (status, resp) = self.http_post(
            peer,
            "prepare-upload",
            "application/json",
            BodySource::Bytes(&prep_body),
            prep_body.len() as u64,
            APPROVAL_TIMEOUT + Duration::from_secs(15),
        )?;

        if status == 204 {
            return Ok(());
        }
        if status != 200 {
            return Err(match status {
                401 => "相手が PIN を要求しています。相手の LocalSend で PIN を無効にしてください".into(),
                403 => "相手が受信を拒否しました".into(),
                409 => "相手がほかの転送を処理中です".into(),
                _ => format!("相手が転送を受け付けませんでした (HTTP {status})"),
            });
        }

        let sid = resp
            .get("sessionId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && s.len() <= 256)
            .ok_or_else(|| "相手の転送許可が不正です".to_string())?
            .to_string();
        let tokens = resp
            .get("files")
            .and_then(Value::as_object)
            .filter(|m| !m.is_empty())
            .ok_or_else(|| "相手の転送許可が不正です".to_string())?;

        let upload_result = (|| -> Result<(), String> {
            for (fid, t_val) in tokens {
                let Some(token) = t_val.as_str().filter(|s| !s.is_empty() && s.len() <= 256) else {
                    return Err("相手のファイル転送許可が不正です".into());
                };
                let Some(src) = sources.get(fid) else {
                    return Err("相手のファイル転送許可が不正です".into());
                };
                let mut q = url::form_urlencoded::Serializer::new(String::new());
                q.append_pair("sessionId", &sid);
                q.append_pair("fileId", fid);
                q.append_pair("token", token);
                let endpoint = format!("upload?{}", q.finish());

                let (st, _) = match src {
                    SourceItem::Bytes(bytes) => self.http_post(
                        peer,
                        &endpoint,
                        "application/octet-stream",
                        BodySource::Bytes(bytes),
                        bytes.len() as u64,
                        IO_TIMEOUT,
                    )?,
                    SourceItem::File(path, expected_size) => {
                        let file = File::open(path).map_err(|e| e.to_string())?;
                        if file.metadata().map_err(|e| e.to_string())?.len() != *expected_size {
                            return Err("選んだファイルのサイズが変わりました".into());
                        }
                        self.http_post(
                            peer,
                            &endpoint,
                            "application/octet-stream",
                            BodySource::File(file, *expected_size),
                            *expected_size,
                            IO_TIMEOUT,
                        )?
                    }
                };
                if st != 200 {
                    return Err(format!("ファイルの転送を完了できませんでした (HTTP {st})"));
                }
            }
            if tokens.len() != files_json.len() {
                return Err(format!(
                    "{}/{} 件を送信しました。残りは相手が受け付けませんでした",
                    tokens.len(),
                    files_json.len()
                ));
            }
            Ok(())
        })();

        if upload_result.is_err() && !self.inner.stop.load(Ordering::Relaxed) {
            let mut q = url::form_urlencoded::Serializer::new(String::new());
            q.append_pair("sessionId", &sid);
            let _ = self.http_post(
                peer,
                &format!("cancel?{}", q.finish()),
                "application/json",
                BodySource::Bytes(b"{}"),
                2,
                Duration::from_secs(5),
            );
        }
        upload_result
    }

    pub fn connect_direct(&self, req_id: u64, host: &str, port: &str, protocol: &str) {
        let host = match validate_direct_host(host) {
            Ok(h) => h,
            Err(e) => {
                self.emit(LocalSendEvent::DirectDone {
                    id: req_id,
                    ok: false,
                    message: e,
                });
                return;
            }
        };
        let port = match validate_direct_port(port) {
            Ok(p) => p,
            Err(e) => {
                self.emit(LocalSendEvent::DirectDone {
                    id: req_id,
                    ok: false,
                    message: e,
                });
                return;
            }
        };
        let protocol = protocol.to_ascii_lowercase();
        if protocol != "https" && protocol != "http" {
            self.emit(LocalSendEvent::DirectDone {
                id: req_id,
                ok: false,
                message: "プロトコルが不正です".into(),
            });
            return;
        }
        let key = (host, port, protocol);
        {
            let mut st = self.inner.state.lock().unwrap();
            if self.inner.stop.load(Ordering::Relaxed) || !st.running {
                drop(st);
                self.emit(LocalSendEvent::DirectDone {
                    id: req_id,
                    ok: false,
                    message: "AirDrop が起動していません".into(),
                });
                return;
            }
            if st.direct_busy.contains(&key) {
                drop(st);
                self.emit(LocalSendEvent::DirectDone {
                    id: req_id,
                    ok: false,
                    message: "接続中です".into(),
                });
                return;
            }
            if !st.direct_targets.contains_key(&key) && st.direct_targets.len() >= 64 {
                drop(st);
                self.emit(LocalSendEvent::DirectDone {
                    id: req_id,
                    ok: false,
                    message: "接続先が多すぎます".into(),
                });
                return;
            }
            st.direct_busy.insert(key.clone());
        }

        let client = self.clone();
        let key_c = key.clone();
        if !self.spawn_job(move || {
            let res = client.discover_direct(&key_c);
            client.inner.state.lock().unwrap().direct_busy.remove(&key_c);
            match res {
                Ok(msg) => client.emit(LocalSendEvent::DirectDone {
                    id: req_id,
                    ok: true,
                    message: msg,
                }),
                Err(msg) => client.emit(LocalSendEvent::DirectDone {
                    id: req_id,
                    ok: false,
                    message: msg,
                }),
            }
        }) {
            self.inner.state.lock().unwrap().direct_busy.remove(&key);
            self.emit(LocalSendEvent::DirectDone {
                id: req_id,
                ok: false,
                message: "接続先を追加できませんでした".into(),
            });
        }
    }

    fn discover_direct(&self, key: &(String, u16, String)) -> Result<String, String> {
        let (host, port, protocol) = key;
        let numeric_ip = (host.as_str(), *port)
            .to_socket_addrs()
            .map_err(|_| "接続先を解決できません".to_string())?
            .find_map(|sa| match sa {
                SocketAddr::V4(v4) => Some(v4.ip().to_string()),
                SocketAddr::V6(_) => None,
            })
            .ok_or_else(|| "接続先を解決できません".to_string())?;

        let captured_fp = Arc::new(Mutex::new(None));
        let body = serde_json::to_vec(&self.info()).map_err(|e| e.to_string())?;
        let (status, mut data) = self.http_post_raw(
            &numeric_ip,
            *port,
            protocol,
            None,
            Arc::clone(&captured_fp),
            "register",
            "application/json",
            BodySource::Bytes(&body),
            body.len() as u64,
            Duration::from_secs(5),
        )?;
        if status != 200 {
            return Err("接続先が応答しません".into());
        }
        if let Some(obj) = data.as_object_mut() {
            obj.insert("port".into(), json!(*port));
            obj.insert("protocol".into(), json!(protocol));
            if protocol == "https" {
                let fp = captured_fp
                    .lock()
                    .unwrap()
                    .clone()
                    .ok_or_else(|| "相手の証明書がありません".to_string())?;
                obj.insert("fingerprint".into(), json!(fp));
            }
        }
        let peer = parse_peer(Some(&data), &numeric_ip).map_err(|e| e.message)?;
        {
            let mut st = self.inner.state.lock().unwrap();
            if peer.fingerprint == st.fingerprint {
                return Err("自分自身には接続できません".into());
            }
            if self.inner.stop.load(Ordering::Relaxed) {
                return Err("AirDrop を終了しました".into());
            }
            st.direct_targets.insert(key.clone(), peer);
        }
        if self.remember(&data, &numeric_ip, true).is_none() {
            return Err("接続先を登録できませんでした".into());
        }
        Ok("接続しました".into())
    }

    fn refresh_direct(&self) {
        let targets: Vec<((String, u16, String), Peer)> = {
            let st = self.inner.state.lock().unwrap();
            if self.inner.stop.load(Ordering::Relaxed) || !st.running {
                return;
            }
            st.direct_targets
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        };
        for (key, peer) in targets {
            {
                let mut st = self.inner.state.lock().unwrap();
                if self.inner.stop.load(Ordering::Relaxed) || !st.running {
                    return;
                }
                if !st.direct_busy.insert(key.clone()) {
                    continue;
                }
            }
            let client = self.clone();
            let key_c = key.clone();
            if !self.spawn_job(move || {
                client.refresh_direct_target(&key_c, &peer);
                client.inner.state.lock().unwrap().direct_busy.remove(&key_c);
            }) {
                self.inner.state.lock().unwrap().direct_busy.remove(&key);
            }
        }
    }

    fn refresh_direct_target(&self, key: &(String, u16, String), peer: &Peer) {
        let (_, port, protocol) = key;
        let body = serde_json::to_vec(&self.info()).unwrap_or_default();
        if let Ok((200, mut data)) = self.http_post(
            peer,
            "register",
            "application/json",
            BodySource::Bytes(&body),
            body.len() as u64,
            Duration::from_secs(5),
        ) {
            if let Some(obj) = data.as_object_mut() {
                obj.insert("port".into(), json!(*port));
                obj.insert("protocol".into(), json!(protocol));
                if protocol == "https" {
                    obj.insert("fingerprint".into(), json!(peer.fingerprint));
                }
            }
            if let Ok(reg) = parse_peer(Some(&data), &peer.host) {
                if reg.fingerprint == peer.fingerprint {
                    self.remember(&data, &peer.host, true);
                }
            }
        }
    }
}

enum BodySource<'a> {
    Bytes(&'a [u8]),
    File(File, u64),
}

fn write_http_request<W: Write>(
    stream: &mut W,
    head: &str,
    body: BodySource<'_>,
    stop: &AtomicBool,
) -> Result<(), String> {
    stream
        .write_all(head.as_bytes())
        .map_err(|e| e.to_string())?;
    match body {
        BodySource::Bytes(b) => {
            stream.write_all(b).map_err(|e| e.to_string())?;
        }
        BodySource::File(mut file, mut remaining) => {
            let mut buf = vec![0u8; BLOCK];
            while remaining > 0 {
                if stop.load(Ordering::Relaxed) {
                    return Err("AirDrop を終了しました".into());
                }
                let to_read = (remaining as usize).min(BLOCK);
                let n = file.read(&mut buf[..to_read]).map_err(|e| e.to_string())?;
                if n == 0 {
                    return Err("ファイルが途中で変更されました".into());
                }
                stream.write_all(&buf[..n]).map_err(|e| e.to_string())?;
                remaining -= n as u64;
            }
        }
    }
    stream.flush().map_err(|e| e.to_string())
}

fn read_http_json_response<R: Read>(stream: &mut R) -> Result<(u16, Value), String> {
    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    if reader.read_line(&mut status_line).map_err(|e| e.to_string())? == 0 {
        return Err("接続が閉じられました".into());
    }
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| "相手の応答が不正です".to_string())?;

    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).map_err(|e| e.to_string())? == 0 {
            break;
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            let kl = k.trim().to_ascii_lowercase();
            let val = v.trim();
            if kl == "content-length" {
                content_length = val.parse().ok();
            } else if kl == "transfer-encoding" && val.eq_ignore_ascii_case("chunked") {
                chunked = true;
            }
        }
    }

    let mut raw = Vec::new();
    if status == 204 {
        return Ok((204, json!({})));
    }
    if chunked {
        let mut total = 0usize;
        loop {
            let mut sz_line = String::new();
            if reader.read_line(&mut sz_line).map_err(|e| e.to_string())? == 0 {
                break;
            }
            let hex_part = sz_line.trim().split(';').next().unwrap_or("");
            let chunk_len = usize::from_str_radix(hex_part, 16)
                .map_err(|_| "相手の応答が不正です".to_string())?;
            if chunk_len == 0 {
                break;
            }
            total += chunk_len;
            if total > MAX_JSON {
                return Err("相手の応答が大きすぎます".into());
            }
            let start = raw.len();
            raw.resize(start + chunk_len, 0);
            reader
                .read_exact(&mut raw[start..])
                .map_err(|e| e.to_string())?;
            let mut crlf = [0u8; 2];
            let _ = reader.read_exact(&mut crlf);
        }
    } else if let Some(len) = content_length {
        if len > MAX_JSON {
            return Err("相手の応答が大きすぎます".into());
        }
        raw.resize(len, 0);
        if len > 0 {
            reader.read_exact(&mut raw).map_err(|e| e.to_string())?;
        }
    } else {
        let mut limited = reader.take((MAX_JSON + 1) as u64);
        limited.read_to_end(&mut raw).map_err(|e| e.to_string())?;
        if raw.len() > MAX_JSON {
            return Err("相手の応答が大きすぎます".into());
        }
    }

    if raw.is_empty() {
        return Ok((status, json!({})));
    }
    let val: Value = serde_json::from_slice(&raw).map_err(|_| "相手の応答が不正です".to_string())?;
    if !val.is_object() {
        return Err("相手の応答が不正です".into());
    }
    Ok((status, val))
}

fn write_json_reply<W: Write>(stream: &mut W, status: u16, val: &Value) -> io::Result<()> {
    let raw = serde_json::to_vec(val).unwrap_or_else(|_| b"{}".to_vec());
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        413 => "Payload Too Large",
        414 => "URI Too Long",
        422 => "Unprocessable Entity",
        _ => "Internal Server Error",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        raw.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(&raw)?;
    stream.flush()
}

fn read_json_body<R: BufRead>(
    headers: &HashMap<String, Vec<String>>,
    reader: &mut R,
) -> Result<Value, ProtocolError> {
    if headers.contains_key("transfer-encoding") {
        return Err(ProtocolError::new(400, "JSON の転送形式が不正です"));
    }
    let lengths = headers.get("content-length").map(Vec::as_slice).unwrap_or(&[]);
    if lengths.len() != 1 || !lengths[0].bytes().all(|b| b.is_ascii_digit()) {
        return Err(ProtocolError::new(400, "JSON の転送形式が不正です"));
    }
    let len: usize = lengths[0]
        .parse()
        .map_err(|_| ProtocolError::new(400, "JSON の転送形式が不正です"))?;
    if len > MAX_JSON {
        return Err(ProtocolError::new(413, "要求が大きすぎます"));
    }
    let mut buf = vec![0u8; len];
    reader
        .read_exact(&mut buf)
        .map_err(|_| ProtocolError::new(400, "転送が途中で切断されました"))?;
    let val: Value =
        serde_json::from_slice(&buf).map_err(|_| ProtocolError::new(400, "JSON が不正です"))?;
    if !val.is_object() {
        return Err(ProtocolError::new(400, "要求が不正です"));
    }
    Ok(val)
}

fn parse_query_strict(query: &str) -> Result<HashMap<String, Vec<String>>, ProtocolError> {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    let mut count = 0usize;
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        count += 1;
        if count > 8 {
            return Err(ProtocolError::new(400, "転送の識別情報が不正です"));
        }
        map.entry(k.into_owned()).or_default().push(v.into_owned());
    }
    Ok(map)
}

fn require_query(query: &HashMap<String, Vec<String>>, key: &str) -> Result<String, ProtocolError> {
    let Some(vals) = query.get(key) else {
        return Err(ProtocolError::new(400, "転送の識別情報が不正です"));
    };
    if vals.len() != 1 || vals[0].is_empty() || vals[0].len() > 256 {
        return Err(ProtocolError::new(400, "転送の識別情報が不正です"));
    }
    Ok(vals[0].clone())
}

fn stream_upload_body<R: BufRead>(
    headers: &HashMap<String, Vec<String>>,
    reader: &mut R,
    expected_size: u64,
    mut on_chunk: impl FnMut(&[u8]) -> Result<(), ProtocolError>,
) -> Result<(), ProtocolError> {
    let te = headers
        .get("transfer-encoding")
        .and_then(|v| v.first())
        .map(String::as_str);
    let lengths = headers.get("content-length").map(Vec::as_slice).unwrap_or(&[]);

    if let Some(transfer) = te {
        if !transfer.eq_ignore_ascii_case("chunked") || !lengths.is_empty() {
            return Err(ProtocolError::new(400, "転送形式が不正です"));
        }
        let mut total = 0u64;
        let mut buf = vec![0u8; BLOCK];
        loop {
            let mut line = String::new();
            let n = reader
                .read_line(&mut line)
                .map_err(|_| ProtocolError::new(400, "転送が途中で切断されました"))?;
            if n == 0 || line.len() > 1024 || !line.ends_with("\r\n") {
                return Err(ProtocolError::new(400, "チャンクが不正です"));
            }
            let raw_hex = line[..line.len() - 2].split(';').next().unwrap_or("");
            if raw_hex.is_empty()
                || raw_hex.len() > 16
                || !raw_hex.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return Err(ProtocolError::new(400, "チャンクサイズが不正です"));
            }
            let mut chunk = u64::from_str_radix(raw_hex, 16)
                .map_err(|_| ProtocolError::new(400, "チャンクサイズが不正です"))?;
            if chunk == 0 {
                let mut trailer_size = 0usize;
                loop {
                    let mut tr = String::new();
                    let tn = reader
                        .read_line(&mut tr)
                        .map_err(|_| ProtocolError::new(400, "トレーラーが不正です"))?;
                    trailer_size += tn;
                    if tn == 0 || !tr.ends_with("\r\n") || trailer_size > 8192 {
                        return Err(ProtocolError::new(400, "トレーラーが不正です"));
                    }
                    if tr == "\r\n" {
                        break;
                    }
                }
                if total != expected_size {
                    return Err(ProtocolError::new(400, "転送サイズが一致しません"));
                }
                return Ok(());
            }
            if total.saturating_add(chunk) > expected_size {
                return Err(ProtocolError::new(400, "転送サイズが大きすぎます"));
            }
            while chunk > 0 {
                let to_read = (chunk as usize).min(BLOCK);
                reader
                    .read_exact(&mut buf[..to_read])
                    .map_err(|_| ProtocolError::new(400, "転送が途中で切断されました"))?;
                on_chunk(&buf[..to_read])?;
                chunk -= to_read as u64;
                total += to_read as u64;
            }
            let mut crlf = [0u8; 2];
            reader
                .read_exact(&mut crlf)
                .map_err(|_| ProtocolError::new(400, "チャンク終端が不正です"))?;
            if &crlf != b"\r\n" {
                return Err(ProtocolError::new(400, "チャンク終端が不正です"));
            }
        }
    } else {
        if lengths.len() != 1
            || !lengths[0].bytes().all(|b| b.is_ascii_digit())
            || lengths[0].parse::<u64>().ok() != Some(expected_size)
        {
            return Err(ProtocolError::new(400, "転送サイズが一致しません"));
        }
        let mut remaining = expected_size;
        let mut buf = vec![0u8; BLOCK];
        while remaining > 0 {
            let to_read = (remaining as usize).min(BLOCK);
            reader
                .read_exact(&mut buf[..to_read])
                .map_err(|_| ProtocolError::new(400, "転送が途中で切断されました"))?;
            on_chunk(&buf[..to_read])?;
            remaining -= to_read as u64;
        }
        Ok(())
    }
}

fn link_unique_file(dir: &Path, temp_path: &Path, name: &str) -> Result<String, ProtocolError> {
    let path = Path::new(name);
    let (stem, ext) = match (path.file_stem(), path.extension()) {
        (Some(s), Some(e)) => (
            s.to_string_lossy().into_owned(),
            format!(".{}", e.to_string_lossy()),
        ),
        _ => (name.to_string(), String::new()),
    };
    for number in 0..10000usize {
        let candidate = if number == 0 {
            name.to_string()
        } else {
            format!("{stem} ({number}){ext}")
        };
        let dest = dir.join(&candidate);
        match fs::hard_link(temp_path, &dest) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(_) => return Err(ProtocolError::new(500, "ファイルを保存できませんでした")),
        }
    }
    Err(ProtocolError::new(409, "同名のファイルが多すぎます"))
}

fn hostname_short() -> String {
    let mut buf = [0u8; 256];
    let ok = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) == 0 };
    if !ok {
        return "ringo".into();
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    let s = String::from_utf8_lossy(&buf[..end]).into_owned();
    s.chars().take(100).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incoming_name_sanitization() {
        assert_eq!(sanitize_incoming_name("photo.jpg").unwrap(), "photo.jpg");
        assert_eq!(sanitize_incoming_name("sub/dir/photo.jpg").unwrap(), "photo.jpg");
        assert!(sanitize_incoming_name("/etc/passwd").is_err());
        assert!(sanitize_incoming_name("../secret").is_err());
        assert!(sanitize_incoming_name("C:\\Windows\\cmd.exe").is_err());
        assert!(sanitize_incoming_name("").is_err());
    }

    #[test]
    fn parse_peer_validates_v2_and_fingerprint() {
        let fp = "A".repeat(64);
        let val = json!({
            "alias": "Pixel",
            "version": "2.1",
            "fingerprint": fp,
            "port": 53317,
            "protocol": "https",
            "deviceType": "mobile",
        });
        let peer = parse_peer(Some(&val), "192.168.0.10").unwrap();
        assert_eq!(peer.alias, "Pixel");
        assert_eq!(peer.port, 53317);

        let bad_fp = json!({"alias": "X", "version": "2.0", "fingerprint": "short", "protocol": "https"});
        assert!(parse_peer(Some(&bad_fp), "192.168.0.10").is_err());
    }
}
