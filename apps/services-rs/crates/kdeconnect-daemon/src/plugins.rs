use crate::clipboard_bridge::{get_current_clipboard_text, set_clipboard_text, EchoGuard};
use crate::crypto::{sha256_hex, DeviceIdentity};
use crate::desktop_notify::{escape_html, DesktopNotifier, NotifyCallback};
use crate::lan::{
    bind_transfer_listener, download_payload_bytes, download_payload_to_file, upload_single_payload,
    DeviceLinkHandle,
};
use crate::packet::{
    now_millis, NetworkPacket, PACKET_TYPE_BATTERY, PACKET_TYPE_CLIPBOARD,
    PACKET_TYPE_CLIPBOARD_CONNECT, PACKET_TYPE_CONNECTIVITY_REPORT, PACKET_TYPE_FINDMYPHONE_REQUEST,
    PACKET_TYPE_MPRIS, PACKET_TYPE_MPRIS_REQUEST, PACKET_TYPE_NOTIFICATION,
    PACKET_TYPE_NOTIFICATION_ACTION, PACKET_TYPE_NOTIFICATION_REPLY,
    PACKET_TYPE_NOTIFICATION_REQUEST, PACKET_TYPE_PING, PACKET_TYPE_SFTP, PACKET_TYPE_SFTP_REQUEST,
    PACKET_TYPE_SHARE_REQUEST, PACKET_TYPE_SHARE_REQUEST_UPDATE, PACKET_TYPE_TELEPHONY,
    PACKET_TYPE_TELEPHONY_REQUEST_MUTE,
};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::env;
use std::fs;
use std::net::IpAddr;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};
use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, Mutex, Notify};
use url::Url;

#[derive(Debug, Clone)]
pub struct BatteryState {
    pub charge: i32,
    pub is_charging: bool,
}

impl Default for BatteryState {
    fn default() -> Self {
        Self {
            charge: -1,
            is_charging: false,
        }
    }
}

impl BatteryState {
    #[allow(dead_code)]
    pub fn icon_name(&self) -> String {
        if self.charge < 0 {
            "battery-missing-symbolic".into()
        } else if self.charge < 10 {
            if self.is_charging {
                "battery-empty-charging-symbolic".into()
            } else {
                "battery-empty-symbolic".into()
            }
        } else if self.charge < 25 {
            if self.is_charging {
                "battery-caution-charging-symbolic".into()
            } else {
                "battery-caution-symbolic".into()
            }
        } else if self.charge < 50 {
            if self.is_charging {
                "battery-low-charging-symbolic".into()
            } else {
                "battery-low-symbolic".into()
            }
        } else if self.charge < 75 {
            if self.is_charging {
                "battery-good-charging-symbolic".into()
            } else {
                "battery-good-symbolic".into()
            }
        } else if self.is_charging {
            "battery-full-charging-symbolic".into()
        } else {
            "battery-full-symbolic".into()
        }
    }
}

#[derive(Debug, Clone)]
pub struct ConnectivityState {
    pub network_type: String,
    pub strength: i32,
}

impl Default for ConnectivityState {
    fn default() -> Self {
        Self {
            network_type: String::new(),
            strength: -1,
        }
    }
}

impl ConnectivityState {
    #[allow(dead_code)]
    pub fn icon_name(&self) -> String {
        let base = match self.strength {
            s if s < 0 => "network-mobile-off",
            0 => "network-mobile-0",
            1 => "network-mobile-20",
            2 => "network-mobile-60",
            3 => "network-mobile-80",
            4 => "network-mobile-100",
            _ => "network-mobile-available",
        };
        let suffix = match self.network_type.as_str() {
            "5G" => "-5g",
            "LTE" => "-lte",
            "HSPA" => "-hspa",
            "UMTS" => "-umts",
            "EDGE" => "-edge",
            "GPRS" => "-gprs",
            _ => "",
        };
        format!("{base}{suffix}")
    }
}

#[derive(Debug, Clone)]
pub struct MprisPlayerState {
    pub is_playing: bool,
    pub volume: i32,
    pub length: i32,
    pub last_position: i64,
    pub last_position_time_ms: i64,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_art_url: String,
    pub local_album_art_url: String,
    pub can_seek: bool,
}

impl Default for MprisPlayerState {
    fn default() -> Self {
        Self {
            is_playing: false,
            volume: 50,
            length: 0,
            last_position: 0,
            last_position_time_ms: now_millis(),
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            album_art_url: String::new(),
            local_album_art_url: String::new(),
            can_seek: false,
        }
    }
}

impl MprisPlayerState {
    pub fn current_position(&self) -> i32 {
        if self.is_playing {
            let delta = (now_millis() - self.last_position_time_ms).max(0);
            (self.last_position + delta) as i32
        } else {
            self.last_position as i32
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct MprisState {
    pub current_player: String,
    pub players: BTreeMap<String, MprisPlayerState>,
}

#[derive(Debug, Clone)]
pub struct PhoneNotification {
    pub public_id: String,
    pub internal_id: String,
    pub app_name: String,
    pub ticker: String,
    pub title: String,
    pub text: String,
    #[allow(dead_code)]
    pub group_name: String,
    pub is_conversation: bool,
    #[allow(dead_code)]
    pub is_group_conversation: bool,
    pub icon_path: String,
    pub dismissable: bool,
    pub has_icon: bool,
    pub silent: bool,
    pub reply_id: String,
    pub actions: Vec<String>,
    pub desktop_nid: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct ShareUploadItem {
    pub path: PathBuf,
    pub filename: String,
    pub size: u64,
    pub creation_ms: i64,
    pub modified_ms: i64,
    pub open: bool,
}

#[derive(Default)]
pub struct SftpState {
    pub mount_point: PathBuf,
    pub mounted: bool,
    pub mount_error: String,
    pub directories: HashMap<String, String>,
    pub child_pid: Option<u32>,
    pub wait_notify: Arc<Notify>,
}

pub fn albumart_cache_dir() -> PathBuf {
    let base = env::var("XDG_CACHE_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env::var("HOME").unwrap_or_else(|_| "/tmp".into())).join(".cache")
        });
    base.join("kdeconnect/albumart")
}

pub fn download_dir() -> PathBuf {
    if let Ok(xdg) = env::var("XDG_DOWNLOAD_DIR") {
        if !xdg.trim().is_empty() {
            return PathBuf::from(xdg);
        }
    }
    let home = env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    let user_dirs = PathBuf::from(&home).join(".config/user-dirs.dirs");
    if let Ok(content) = fs::read_to_string(user_dirs) {
        for line in content.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("XDG_DOWNLOAD_DIR=") {
                let unquoted = rest.trim_matches('"').replace("$HOME", &home);
                if !unquoted.is_empty() {
                    return PathBuf::from(unquoted);
                }
            }
        }
    }
    PathBuf::from(home).join("Downloads")
}

pub fn sftp_mount_dir(device_id: &str) -> PathBuf {
    let base = env::var("XDG_RUNTIME_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(env::temp_dir);
    base.join(device_id)
}

pub fn clean_filename(raw: &str) -> String {
    let base = raw.rsplit('/').next().unwrap_or(raw);
    let base = base.rsplit('\\').next().unwrap_or(base);
    let filtered: String = base
        .chars()
        .filter(|&c| c != '\0')
        .collect();
    if filtered.is_empty() || filtered == "." || filtered == ".." {
        format!("file_{}", now_millis())
    } else {
        filtered
    }
}

pub fn unique_destination(dir: &Path, filename: &str) -> PathBuf {
    let candidate = dir.join(filename);
    if !candidate.exists() {
        return candidate;
    }
    let p = Path::new(filename);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or(filename);
    let ext = p.extension().and_then(|s| s.to_str());
    for n in 1..10_000 {
        let next_name = match ext {
            Some(e) if !e.is_empty() => format!("{stem} ({n}).{e}"),
            _ => format!("{stem} ({n})"),
        };
        let p = dir.join(next_name);
        if !p.exists() {
            return p;
        }
    }
    dir.join(format!("{stem}_{}", now_millis()))
}

pub fn extract_auth_code(action: &str) -> Option<String> {
    let cleaned: String = action.chars().filter(|&c| c != '\u{2063}').collect();
    for tok in cleaned.split(|c: char| !c.is_ascii_alphanumeric()) {
        if (4..=10).contains(&tok.len()) && tok.bytes().all(|b| b.is_ascii_digit()) {
            return Some(tok.to_string());
        }
    }
    None
}

pub fn format_conversation_text(conv: &[serde_json::Value], initial_title: &str) -> String {
    let mut out = String::new();
    let mut prev_sender = initial_title.to_string();
    for item in conv {
        let sender = item.get("sender").and_then(|v| v.as_str()).unwrap_or("");
        let content = item.get("content").and_then(|v| v.as_str()).unwrap_or("");
        if sender != prev_sender {
            out.push_str("<b>");
            out.push_str(&escape_html(sender));
            out.push_str("</b>\n");
            prev_sender = sender.to_string();
        }
        out.push_str(&escape_html(content));
        out.push_str("<br/>");
    }
    if out.ends_with("<br/>") {
        out.truncate(out.len() - 5);
    }
    out
}

pub fn format_desktop_notification_body(
    title: &str,
    text: &str,
    ticker: &str,
    app_name: &str,
    is_conversation: bool,
) -> String {
    let esc_title = escape_html(title);
    let esc_ticker = escape_html(ticker);
    let esc_text = if is_conversation {
        text.to_string()
    } else {
        escape_html(text)
    };
    if esc_title.is_empty() && esc_text.is_empty() {
        esc_ticker
    } else if app_name == title || esc_title.is_empty() {
        esc_text
    } else if esc_text.is_empty() {
        esc_title
    } else {
        format!("{esc_title}: {esc_text}")
    }
}

pub fn notification_icon_dir() -> PathBuf {
    let user = env::var("USER").unwrap_or_else(|_| "user".into());
    let dir = env::temp_dir().join(format!("kdeconnect_{user}"));
    let _ = fs::create_dir_all(&dir);
    dir
}

pub async fn run_share_uploader(
    mut rx: mpsc::UnboundedReceiver<ShareUploadItem>,
    device_id: String,
    device_name: String,
    identity: Arc<DeviceIdentity>,
    pinned_cert: Option<Vec<u8>>,
    link: DeviceLinkHandle,
    bind_addr: IpAddr,
    notifier: DesktopNotifier,
) {
    let mut total_files = 0usize;
    let mut total_bytes = 0u64;
    let mut items: VecDeque<ShareUploadItem> = VecDeque::new();
    while let Some(first) = rx.recv().await {
        items.push_back(first);
        while let Ok(more) = rx.try_recv() {
            items.push_back(more);
        }
        total_files += items.len();
        total_bytes += items.iter().map(|i| i.size).sum::<u64>();

        while let Some(item) = items.pop_front() {
            while let Ok(more) = rx.try_recv() {
                total_files += 1;
                total_bytes += more.size;
                items.push_back(more);
                let mut upd = NetworkPacket::new(PACKET_TYPE_SHARE_REQUEST_UPDATE);
                upd.set("numberOfFiles", total_files as i64);
                upd.set("totalPayloadSize", total_bytes as i64);
                link.send(upd);
            }

            let Ok((listener, port)) = bind_transfer_listener(bind_addr).await else {
                notifier
                    .send_simple(&device_name, "ファイル送信用のポートを開けません", "dialog-error")
                    .await;
                continue;
            };

            let mut np = NetworkPacket::new(PACKET_TYPE_SHARE_REQUEST);
            np.set("filename", item.filename.as_str());
            np.set("creationTime", item.creation_ms);
            np.set("lastModified", item.modified_ms);
            np.set("open", item.open);
            np.set("numberOfFiles", total_files as i64);
            np.set("totalPayloadSize", total_bytes as i64);
            np.payload_size = Some(item.size as i64);
            np.payload_port = Some(port);

            if !link.send(np) {
                break;
            }
            if let Err(e) = upload_single_payload(
                &listener,
                &identity,
                &device_id,
                pinned_cert.clone(),
                &item.path,
            )
            .await
            {
                notifier
                    .send_simple(&device_name, &format!("送信に失敗しました: {e}"), "dialog-error")
                    .await;
            }
        }
        total_files = 0;
        total_bytes = 0;
    }
}

pub fn build_share_upload_item(path: &Path, open: bool) -> Result<ShareUploadItem, String> {
    let meta = fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("通常ファイルではありません: {}", path.display()));
    }
    let filename = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file")
        .to_string();
    let modified_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let creation_ms = meta
        .created()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(modified_ms);
    Ok(ShareUploadItem {
        path: path.to_path_buf(),
        filename,
        size: meta.len(),
        creation_ms,
        modified_ms,
        open,
    })
}

pub async fn handle_incoming_share(
    pkt: &NetworkPacket,
    device_id: &str,
    device_name: &str,
    peer_ip: IpAddr,
    identity: Arc<DeviceIdentity>,
    pinned_cert: Option<Vec<u8>>,
    conn: &zbus::Connection,
    echo_guard: &Arc<Mutex<EchoGuard>>,
    notifier: &DesktopNotifier,
    on_received: impl Fn(String) + Send,
) {
    if pkt.payload_port.is_some() || pkt.has("filename") {
        let raw_name = pkt
            .get_str("filename")
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("{}", now_millis()));
        let filename = clean_filename(&raw_name);
        let dir = download_dir();
        if let Err(e) = fs::create_dir_all(&dir) {
            notifier
                .send_simple(device_name, &format!("保存先を作成できません: {e}"), "dialog-error")
                .await;
            return;
        }
        let dest = unique_destination(&dir, &filename);
        let transfer_res = if let Some(port) = pkt.payload_port {
            download_payload_to_file(&identity, peer_ip, port, device_id, pinned_cert, &dest).await
        } else {
            fs::write(&dest, &[])
                .map(|_| 0u64)
                .map_err(|e| e.to_string())
        };
        match transfer_res {
            Ok(_) => {
                if let Some(mtime_ms) = pkt.get_i64("lastModified").filter(|&t| t > 0) {
                    if let Ok(f) = fs::OpenOptions::new().write(true).open(&dest) {
                        let st = UNIX_EPOCH + Duration::from_millis(mtime_ms as u64);
                        let _ = f.set_modified(st);
                    }
                }
                let uri = Url::from_file_path(&dest)
                    .map(|u| u.to_string())
                    .unwrap_or_else(|_| format!("file://{}", dest.display()));
                let open = pkt.get_bool("open").unwrap_or(false);
                if open {
                    let _ = tokio::process::Command::new("xdg-open")
                        .arg(&uri)
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn();
                }
                notifier
                    .send_simple(
                        &format!("{device_name} から受信しました"),
                        dest.file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or(&filename),
                        "document-save",
                    )
                    .await;
                on_received(uri);
            }
            Err(e) => {
                let _ = fs::remove_file(&dest);
                notifier
                    .send_simple(
                        device_name,
                        &format!("{filename} の受信に失敗しました: {e}"),
                        "dialog-error",
                    )
                    .await;
            }
        }
    } else if let Some(text) = pkt.get_str("text") {
        let _ = set_clipboard_text(conn, echo_guard, text).await;
        notifier
            .send_simple(
                &format!("{device_name} から共有されたテキストをコピーしました"),
                text,
                "edit-copy",
            )
            .await;
    } else if let Some(url_str) = pkt.get_str("url") {
        let _ = tokio::process::Command::new("xdg-open")
            .arg(url_str)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        on_received(url_str.to_string());
    }
}

pub fn spawn_sftp_mount(
    sftp: Arc<Mutex<SftpState>>,
    device_id: String,
    device_name: String,
    peer_ip: IpAddr,
    private_key_path: PathBuf,
    pkt: NetworkPacket,
    notifier: DesktopNotifier,
    on_mounted: impl Fn() + Send + 'static,
    on_unmounted: impl Fn() + Send + 'static,
) {
    tokio::spawn(async move {
        let user = pkt.get_str("user").unwrap_or("").to_string();
        let port_str = pkt
            .get_i64("port")
            .map(|p| p.to_string())
            .or_else(|| pkt.get_str("port").map(ToString::to_string))
            .unwrap_or_default();
        let password = pkt.get_str("password").unwrap_or("").to_string();
        let path_single = pkt.get_str("path").unwrap_or("/").to_string();
        if user.is_empty() || port_str.is_empty() || password.is_empty() {
            let mut g = sftp.lock().await;
            g.mount_error = "Invalid sftp packet received".into();
            g.wait_notify.notify_waiters();
            return;
        }

        unmount_sftp_locked(&sftp).await;

        let mount_point = sftp_mount_dir(&device_id);
        let _ = fs::create_dir_all(&mount_point);

        let mut dirs = HashMap::new();
        let has_multi = pkt.has("multiPaths");
        if has_multi {
            let paths = pkt.get_string_list("multiPaths");
            let names = pkt.get_string_list("pathNames");
            for (p, n) in paths.into_iter().zip(names.into_iter()) {
                dirs.insert(format!("{}{}", mount_point.display(), p), n);
            }
        } else {
            dirs.insert(mount_point.to_string_lossy().into_owned(), "All files".into());
            dirs.insert(
                format!("{}/DCIM/Camera", mount_point.display()),
                "Camera pictures".into(),
            );
        }

        let remote_path = if has_multi { "/" } else { &path_single };
        let ip_fmt = match peer_ip {
            IpAddr::V4(v4) => v4.to_string(),
            IpAddr::V6(v6) => format!("[{v6}]"),
        };

        let sshfs_bin = env::var("KDECONNECT_SSHFS_BIN")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "sshfs".to_string());

        let uid = unsafe { libc::getuid() };
        let gid = unsafe { libc::getgid() };

        let mut cmd = tokio::process::Command::new(&sshfs_bin);
        cmd.arg(format!("{user}@{ip_fmt}:{remote_path}"))
            .arg(&mount_point)
            .arg("-p")
            .arg(&port_str)
            .arg("-s")
            .arg("-f")
            .arg("-F")
            .arg("/dev/null")
            .arg("-o")
            .arg(format!("IdentityFile={}", private_key_path.display()))
            .arg("-o")
            .arg("StrictHostKeyChecking=no")
            .arg("-o")
            .arg("UserKnownHostsFile=/dev/null")
            .arg("-o")
            .arg(format!("uid={uid}"))
            .arg("-o")
            .arg(format!("gid={gid}"))
            .arg("-o")
            .arg("reconnect")
            .arg("-o")
            .arg("ServerAliveInterval=30")
            .arg("-o")
            .arg("password_stdin")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                let msg = format!("Failed to start sshfs: {e}");
                let mut g = sftp.lock().await;
                g.mount_error = msg.clone();
                g.wait_notify.notify_waiters();
                notifier.send_simple(&device_name, &msg, "dialog-error").await;
                on_unmounted();
                return;
            }
        };

        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(password.as_bytes()).await;
            let _ = stdin.write_all(b"\n").await;
            let _ = stdin.shutdown().await;
        }

        let pid = child.id();
        {
            let mut g = sftp.lock().await;
            g.mount_point = mount_point.clone();
            g.directories = dirs;
            g.child_pid = pid;
            g.mount_error.clear();
        }

        // Wait until mount_point becomes a distinct FUSE mount (device ID differs from parent) or child exits
        let parent_dev = mount_point
            .parent()
            .and_then(|p| fs::metadata(p).ok())
            .map(|m| m.dev());
        let mut mounted_ok = false;
        for _ in 0..200 {
            if let Ok(Some(_status)) = child.try_wait() {
                break;
            }
            if let (Some(p_dev), Ok(m)) = (parent_dev, fs::metadata(&mount_point)) {
                if m.dev() != p_dev {
                    mounted_ok = true;
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        if !mounted_ok {
            let out = child.wait_with_output().await;
            let err_msg = match out {
                Ok(o) => {
                    let s = String::from_utf8_lossy(&o.stderr).trim().to_string();
                    if s.is_empty() {
                        format!(
                            "Failed to mount filesystem (exit {:?})",
                            o.status.code()
                        )
                    } else {
                        s
                    }
                }
                Err(e) => format!("sshfs error: {e}"),
            };
            let mut g = sftp.lock().await;
            g.mounted = false;
            g.child_pid = None;
            g.mount_error = err_msg.clone();
            g.wait_notify.notify_waiters();
            notifier
                .send_simple(&device_name, &err_msg, "dialog-error")
                .await;
            on_unmounted();
            return;
        }

        {
            let mut g = sftp.lock().await;
            g.mounted = true;
            g.wait_notify.notify_waiters();
        }
        on_mounted();

        let _ = child.wait().await;
        {
            let mut g = sftp.lock().await;
            g.mounted = false;
            g.child_pid = None;
            g.wait_notify.notify_waiters();
        }
        run_fusermount_unmount(&mount_point).await;
        on_unmounted();
    });
}

pub async fn unmount_sftp_locked(sftp: &Arc<Mutex<SftpState>>) {
    let (pid, mp, was_mounted) = {
        let mut g = sftp.lock().await;
        let was = g.mounted;
        g.mounted = false;
        (g.child_pid.take(), g.mount_point.clone(), was)
    };
    if let Some(p) = pid {
        unsafe {
            libc::kill(p as libc::pid_t, libc::SIGTERM);
        }
    }
    if was_mounted || !mp.as_os_str().is_empty() {
        run_fusermount_unmount(&mp).await;
    }
}

async fn run_fusermount_unmount(mp: &Path) {
    if mp.as_os_str().is_empty() || !mp.exists() {
        return;
    }
    for (bin, args) in [
        ("/run/wrappers/bin/fusermount3", vec!["-u"]),
        ("fusermount3", vec!["-u"]),
        ("fusermount", vec!["-u"]),
        ("umount", vec![]),
    ] {
        let mut cmd = tokio::process::Command::new(bin);
        for a in args {
            cmd.arg(a);
        }
        cmd.arg(mp)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Ok(status) = cmd.status().await {
            if status.success() {
                break;
            }
        }
    }
}

pub fn build_clipboard_packet(text: &str) -> NetworkPacket {
    let mut np = NetworkPacket::new(PACKET_TYPE_CLIPBOARD);
    np.set("content", text);
    np
}

#[allow(dead_code)]
pub fn build_clipboard_connect_packet(text: &str, timestamp_ms: i64) -> NetworkPacket {
    let mut np = NetworkPacket::new(PACKET_TYPE_CLIPBOARD_CONNECT);
    np.set("content", text);
    np.set("timestamp", timestamp_ms);
    np
}

pub fn build_findmyphone_packet() -> NetworkPacket {
    NetworkPacket::new(PACKET_TYPE_FINDMYPHONE_REQUEST)
}

pub fn build_telephony_mute_packet() -> NetworkPacket {
    let mut np = NetworkPacket::new(PACKET_TYPE_TELEPHONY_REQUEST_MUTE);
    np.set("action", "mute");
    np
}

pub fn build_mpris_action_packet(player: &str, action: &str) -> NetworkPacket {
    let mut np = NetworkPacket::new(PACKET_TYPE_MPRIS_REQUEST);
    np.set("player", player);
    np.set("action", action);
    np
}

pub fn build_mpris_request_player_list() -> NetworkPacket {
    let mut np = NetworkPacket::new(PACKET_TYPE_MPRIS_REQUEST);
    np.set("requestPlayerList", true);
    np
}

pub fn build_mpris_request_player_status(player: &str) -> NetworkPacket {
    let mut np = NetworkPacket::new(PACKET_TYPE_MPRIS_REQUEST);
    np.set("player", player);
    np.set("requestNowPlaying", true);
    np.set("requestVolume", true);
    np
}

pub fn build_mpris_request_album_art(player: &str, url: &str) -> NetworkPacket {
    let mut np = NetworkPacket::new(PACKET_TYPE_MPRIS_REQUEST);
    np.set("player", player);
    np.set("albumArtUrl", url);
    np
}

pub fn build_mpris_seek_packet(player: &str, offset: i32) -> NetworkPacket {
    let mut np = NetworkPacket::new(PACKET_TYPE_MPRIS_REQUEST);
    np.set("player", player);
    np.set("Seek", offset);
    np
}

pub fn build_mpris_volume_packet(player: &str, volume: i32) -> NetworkPacket {
    let mut np = NetworkPacket::new(PACKET_TYPE_MPRIS_REQUEST);
    np.set("player", player);
    np.set("setVolume", volume);
    np
}

pub fn build_mpris_position_packet(player: &str, pos: i32) -> NetworkPacket {
    let mut np = NetworkPacket::new(PACKET_TYPE_MPRIS_REQUEST);
    np.set("player", player);
    np.set("SetPosition", pos);
    np
}

pub fn build_notifications_request_all() -> NetworkPacket {
    let mut np = NetworkPacket::new(PACKET_TYPE_NOTIFICATION_REQUEST);
    np.set("request", true);
    np
}

pub fn build_notification_dismiss(internal_id: &str) -> NetworkPacket {
    let mut np = NetworkPacket::new(PACKET_TYPE_NOTIFICATION_REQUEST);
    np.set("cancel", internal_id);
    np
}

pub fn build_notification_reply(reply_id: &str, message: &str) -> NetworkPacket {
    let mut np = NetworkPacket::new(PACKET_TYPE_NOTIFICATION_REPLY);
    np.set("requestReplyId", reply_id);
    np.set("message", message);
    np
}

pub fn build_notification_action(key: &str, action: &str) -> NetworkPacket {
    let mut np = NetworkPacket::new(PACKET_TYPE_NOTIFICATION_ACTION);
    np.set("key", key);
    np.set("action", action);
    np
}

pub fn build_sftp_browse_request() -> NetworkPacket {
    let mut np = NetworkPacket::new(PACKET_TYPE_SFTP_REQUEST);
    np.set("startBrowsing", true);
    np
}

pub fn build_ping_packet(msg: Option<&str>) -> NetworkPacket {
    let mut np = NetworkPacket::new(PACKET_TYPE_PING);
    if let Some(m) = msg.filter(|s| !s.is_empty()) {
        np.set("message", m);
    }
    np
}

pub async fn fetch_and_cache_album_art(
    identity: Arc<DeviceIdentity>,
    peer_ip: IpAddr,
    port: u16,
    device_id: &str,
    pinned_cert: Option<Vec<u8>>,
    remote_url: &str,
) -> Option<String> {
    let cache_dir = albumart_cache_dir();
    let _ = fs::create_dir_all(&cache_dir);
    let key = &sha256_hex(remote_url.as_bytes())[..16];
    let dest = cache_dir.join(format!("{key}.jpg"));
    if dest.exists() {
        return Url::from_file_path(&dest).ok().map(|u| u.to_string());
    }
    let bytes = download_payload_bytes(
        &identity,
        peer_ip,
        port,
        device_id,
        pinned_cert,
        5 * 1024 * 1024,
    )
    .await
    .ok()?;
    fs::write(&dest, &bytes).ok()?;
    Url::from_file_path(&dest).ok().map(|u| u.to_string())
}

pub async fn fetch_and_cache_notification_icon(
    identity: Arc<DeviceIdentity>,
    peer_ip: IpAddr,
    port: u16,
    device_id: &str,
    pinned_cert: Option<Vec<u8>>,
    payload_hash: &str,
) -> Option<String> {
    let safe_hash: String = payload_hash
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    if safe_hash.is_empty() {
        return None;
    }
    let dest = notification_icon_dir().join(&safe_hash);
    if dest.exists() {
        return Some(dest.to_string_lossy().into_owned());
    }
    download_payload_to_file(&identity, peer_ip, port, device_id, pinned_cert, &dest)
        .await
        .ok()?;
    Some(dest.to_string_lossy().into_owned())
}

pub fn parse_battery_packet(pkt: &NetworkPacket) -> BatteryState {
    BatteryState {
        charge: pkt.get_i64("currentCharge").unwrap_or(-1) as i32,
        is_charging: pkt.get_bool("isCharging").unwrap_or(false),
    }
}

pub fn parse_connectivity_packet(pkt: &NetworkPacket) -> Option<ConnectivityState> {
    let map = pkt.body.get("signalStrengths")?.as_object()?;
    let first = map.values().next()?.as_object()?;
    let network_type = first
        .get("networkType")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let strength = first
        .get("signalStrength")
        .and_then(|v| v.as_i64())
        .unwrap_or(-1) as i32;
    Some(ConnectivityState {
        network_type,
        strength,
    })
}

pub fn album_art_cached_url(remote_url: &str) -> Option<String> {
    if remote_url.is_empty() {
        return None;
    }
    let key = &sha256_hex(remote_url.as_bytes())[..16];
    let dest = albumart_cache_dir().join(format!("{key}.jpg"));
    if dest.exists() {
        Url::from_file_path(&dest).ok().map(|u| u.to_string())
    } else {
        None
    }
}

pub async fn show_phone_desktop_notification(
    notifier: &DesktopNotifier,
    device_id: &str,
    device_name: &str,
    noti: &mut PhoneNotification,
) {
    if noti.silent {
        return;
    }
    let body = format_desktop_notification_body(
        &noti.title,
        &noti.text,
        &noti.ticker,
        &noti.app_name,
        noti.is_conversation,
    );
    let mut actions: Vec<&str> = Vec::new();
    for a in &noti.actions {
        actions.push(a.as_str());
        actions.push(a.as_str());
    }
    let mut hints = HashMap::new();
    hints.insert("desktop-entry", zbus::zvariant::Value::from("org.kde.kdeconnect.daemon"));
    hints.insert("resident", zbus::zvariant::Value::from(true));
    hints.insert("x-kde-origin-name", zbus::zvariant::Value::from(device_name));
    hints.insert("x-kdeconnect-source-device", zbus::zvariant::Value::from(device_name));

    let icon = if !noti.icon_path.is_empty() && Path::new(&noti.icon_path).exists() {
        noti.icon_path.as_str()
    } else {
        "kdeconnect"
    };

    let nid = notifier
        .notify(
            noti.desktop_nid.unwrap_or(0),
            icon,
            &noti.app_name,
            &body,
            &actions,
            hints,
            -1,
            Some(NotifyCallback::PhoneNotification {
                device_id: device_id.to_string(),
                internal_id: noti.internal_id.clone(),
            }),
        )
        .await;
    if let Some(id) = nid {
        noti.desktop_nid = Some(id);
    }
}

pub async fn current_clipboard_to_send(conn: &zbus::Connection) -> Option<String> {
    get_current_clipboard_text(conn).await
}

pub const _KEEP_PKT_TYPES: &[&str] = &[
    PACKET_TYPE_BATTERY,
    PACKET_TYPE_CONNECTIVITY_REPORT,
    PACKET_TYPE_MPRIS,
    PACKET_TYPE_TELEPHONY,
    PACKET_TYPE_NOTIFICATION,
    PACKET_TYPE_SFTP,
];
