use std::collections::{BTreeSet, HashMap, HashSet};
use std::env;
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rand::Rng;
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const HID_ID: &str = "0003:0000056E:000010FF";
pub const CONFIG_DESCRIPTOR: &[u8] = &[
    0x06, 0xef, 0xff, 0x09, 0x00, 0xa1, 0x01, 0x85, 0x06, 0x15, 0x00, 0x26, 0xff, 0x00, 0x95,
    0x3f, 0x75, 0x08, 0x09, 0x01, 0x81, 0x02, 0x09, 0x02, 0x91, 0x02, 0x09, 0x03, 0xb1, 0x02,
    0xc0,
];

const HIDIOCGRAWINFO: libc::c_ulong = 0x8008_4803;
const HIDIOCSFEATURE: libc::c_ulong = 0xC040_4806;
const HIDIOCGFEATURE: libc::c_ulong = 0xC040_4807;
const HIDIOCGRAWDESCSIZE: libc::c_ulong = 0x8004_4801;
const HIDIOCGRAWDESC: libc::c_ulong = 0x9004_4802;

pub const DEFAULT_LOCK_TIMEOUT_MS: u64 = 6000;
pub const DEFAULT_POLL_INTERVAL_MS: u64 = 50;
pub const DEFAULT_RETRY_DELAY_MS: u64 = 1000;
pub const MAX_RETRIES: usize = 2;

#[derive(Clone, Copy)]
pub struct ActionDef {
    pub key: &'static str,
    pub label: &'static str,
    pub function_id: u16,
    pub method: u8,
}

pub const ACTIONS: &[ActionDef] = &[
    ActionDef { key: "default", label: "初期の割り当て", function_id: 0, method: 1 },
    ActionDef { key: "left", label: "左クリック", function_id: 1, method: 3 },
    ActionDef { key: "right", label: "右クリック", function_id: 2, method: 3 },
    ActionDef { key: "middle", label: "中クリック", function_id: 3, method: 3 },
    ActionDef { key: "back", label: "戻る", function_id: 4, method: 3 },
    ActionDef { key: "forward", label: "進む", function_id: 7, method: 3 },
    ActionDef { key: "double_click", label: "ダブルクリック", function_id: 6, method: 1 },
    ActionDef { key: "copy", label: "コピー", function_id: 20, method: 1 },
    ActionDef { key: "paste", label: "貼り付け", function_id: 22, method: 1 },
    ActionDef { key: "cut", label: "切り取り", function_id: 24, method: 1 },
    ActionDef { key: "undo", label: "元に戻す", function_id: 26, method: 1 },
    ActionDef { key: "redo", label: "やり直し", function_id: 28, method: 1 },
    ActionDef { key: "save", label: "保存", function_id: 30, method: 1 },
    ActionDef { key: "tab_close", label: "タブを閉じる", function_id: 40, method: 1 },
    ActionDef { key: "volume_up", label: "音量を上げる", function_id: 51, method: 3 },
    ActionDef { key: "volume_down", label: "音量を下げる", function_id: 52, method: 3 },
    ActionDef { key: "mute", label: "ミュート", function_id: 53, method: 1 },
    ActionDef { key: "previous_track", label: "前のトラック", function_id: 54, method: 1 },
    ActionDef { key: "next_track", label: "次のトラック", function_id: 55, method: 1 },
    ActionDef { key: "play_pause", label: "再生/一時停止", function_id: 56, method: 1 },
    ActionDef { key: "disabled", label: "無効", function_id: 57, method: 1 },
    ActionDef { key: "cycle_profile", label: "プロファイル切替", function_id: 58, method: 1 },
];

pub fn action_label(key: &str) -> Option<&'static str> {
    ACTIONS.iter().find(|a| a.key == key).map(|a| a.label)
}

pub fn action_code(key: &str) -> Option<(u16, u8)> {
    ACTIONS
        .iter()
        .find(|a| a.key == key)
        .map(|a| (a.function_id, a.method))
}

pub fn valid_dpi(dpi: u16) -> bool {
    if (100..=950).contains(&dpi) && dpi % 50 == 0 {
        return true;
    }
    if (1000..=4000).contains(&dpi) && dpi % 100 == 0 {
        return true;
    }
    false
}

pub fn checksum(data: &[u8]) -> u16 {
    const BASIS: [u16; 8] = [0x1e, 0x3c, 0x37, 0x21, 0x0d, 0x1a, 0x34, 0x27];
    let mut c: u16 = 0xffff;
    for &b in data {
        let n = ((c >> 8) as u8) ^ b;
        let mut t: u16 = 0;
        for (i, &basis) in BASIS.iter().enumerate() {
            if (n & (1 << i)) != 0 {
                t ^= basis;
            }
        }
        c = (c << 8) ^ t;
    }
    c
}

#[derive(Debug, Clone)]
pub enum ElecomError {
    Transport(String),
    Device(String),
    Backend(String),
    Value(String),
}

impl std::fmt::Display for ElecomError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ElecomError::Transport(m)
            | ElecomError::Device(m)
            | ElecomError::Backend(m)
            | ElecomError::Value(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for ElecomError {}

#[derive(Debug, Clone)]
pub struct TimingConfig {
    pub lock_timeout: Duration,
    pub poll_interval: Duration,
    pub retry_delay: Duration,
}

impl Default for TimingConfig {
    fn default() -> Self {
        Self {
            lock_timeout: Duration::from_millis(DEFAULT_LOCK_TIMEOUT_MS),
            poll_interval: Duration::from_millis(DEFAULT_POLL_INTERVAL_MS),
            retry_delay: Duration::from_millis(DEFAULT_RETRY_DELAY_MS),
        }
    }
}

pub trait Transport {
    fn set_feature(&mut self, data: &[u8]) -> Result<(), ElecomError>;
    fn get_feature(&mut self) -> Result<Option<Vec<u8>>, ElecomError>;
    fn close(&mut self) -> Result<(), ElecomError>;
}

pub struct HidTransport {
    fd: Option<libc::c_int>,
    lock_fd: Option<libc::c_int>,
}

impl HidTransport {
    pub fn open(path: &str) -> Result<Self, ElecomError> {
        let re = Regex::new(r"^/dev/hidraw[0-9]+$").unwrap();
        if !re.is_match(path) {
            return Err(ElecomError::Device("設定用デバイスのパスが不正です".into()));
        }
        let mut transport = Self {
            fd: None,
            lock_fd: None,
        };
        let uid = unsafe { libc::getuid() };
        let runtime = env::var("XDG_RUNTIME_DIR")
            .ok()
            .map(PathBuf::from)
            .filter(|p| {
                fs::symlink_metadata(p)
                    .map(|m| m.is_dir() && m.uid() == uid)
                    .unwrap_or(false)
            })
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        let dir = runtime.join(format!("elecom-mouse-{uid}"));
        if let Err(e) = fs::create_dir_all(&dir) {
            return Err(ElecomError::Device(format!("レシーバーを開けません: {e}")));
        }
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
        let dir_meta = fs::symlink_metadata(&dir)
            .map_err(|e| ElecomError::Device(format!("レシーバーを開けません: {e}")))?;
        if !dir_meta.is_dir() || dir_meta.uid() != uid || (dir_meta.mode() & 0o077) != 0 {
            return Err(ElecomError::Device(
                "通信ロックの保存先の権限が不正です".into(),
            ));
        }

        let dev_name = Path::new(path)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let sys_dev = Path::new("/sys/class/hidraw").join(dev_name).join("device");
        let identity = fs::canonicalize(&sys_dev)
            .map_err(|e| ElecomError::Device(format!("レシーバーを開けません: {e}")))?;
        let digest = hex::encode(Sha256::digest(identity.to_string_lossy().as_bytes()));
        let lockpath = dir.join(digest);
        let c_lock = CString::new(lockpath.to_string_lossy().as_bytes())
            .map_err(|_| ElecomError::Device("通信ロックパスが不正です".into()))?;
        let lfd = unsafe {
            libc::open(
                c_lock.as_ptr(),
                libc::O_CREAT | libc::O_RDWR | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600,
            )
        };
        if lfd < 0 {
            let err = std::io::Error::last_os_error();
            return Err(map_open_error(err));
        }
        transport.lock_fd = Some(lfd);
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(lfd, &mut st) } != 0 {
            let err = std::io::Error::last_os_error();
            let _ = transport.close();
            return Err(ElecomError::Device(format!("レシーバーを開けません: {err}")));
        }
        if (st.st_mode & libc::S_IFMT) != libc::S_IFREG || st.st_uid != uid {
            let _ = transport.close();
            return Err(ElecomError::Device("通信ロックファイルが不正です".into()));
        }
        if unsafe { libc::flock(lfd, libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let err = std::io::Error::last_os_error();
            let _ = transport.close();
            return Err(map_open_error(err));
        }

        let c_path = CString::new(path)
            .map_err(|_| ElecomError::Device("設定用デバイスのパスが不正です".into()))?;
        let fd = unsafe {
            libc::open(
                c_path.as_ptr(),
                libc::O_RDWR | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            let _ = transport.close();
            return Err(map_open_error(err));
        }
        transport.fd = Some(fd);

        let mut dev_st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut dev_st) } != 0
            || (dev_st.st_mode & libc::S_IFMT) != libc::S_IFCHR
        {
            let _ = transport.close();
            return Err(ElecomError::Device("設定用デバイスではありません".into()));
        }

        let mut raw_info = [0u8; 8];
        if unsafe { libc::ioctl(fd, HIDIOCGRAWINFO, raw_info.as_mut_ptr()) } < 0 {
            let err = std::io::Error::last_os_error();
            let _ = transport.close();
            return Err(ElecomError::Device(format!("レシーバーを開けません: {err}")));
        }
        let bustype = u32::from_le_bytes(raw_info[0..4].try_into().unwrap());
        let vid = u16::from_le_bytes(raw_info[4..6].try_into().unwrap());
        let pid = u16::from_le_bytes(raw_info[6..8].try_into().unwrap());
        if (bustype, vid, pid) != (3, 0x056e, 0x10ff) {
            let _ = transport.close();
            return Err(ElecomError::Device("ELECOM Bridge E ではありません".into()));
        }

        let mut size_buf = [0u8; 4];
        if unsafe { libc::ioctl(fd, HIDIOCGRAWDESCSIZE, size_buf.as_mut_ptr()) } < 0 {
            let err = std::io::Error::last_os_error();
            let _ = transport.close();
            return Err(ElecomError::Device(format!("レシーバーを開けません: {err}")));
        }
        let length = u32::from_le_bytes(size_buf) as usize;
        if length != CONFIG_DESCRIPTOR.len() {
            let _ = transport.close();
            return Err(ElecomError::Device(
                "設定用 HID インターフェースではありません".into(),
            ));
        }

        let mut desc_buf = vec![0u8; 4100];
        desc_buf[0..4].copy_from_slice(&(length as u32).to_le_bytes());
        if unsafe { libc::ioctl(fd, HIDIOCGRAWDESC, desc_buf.as_mut_ptr()) } < 0 {
            let err = std::io::Error::last_os_error();
            let _ = transport.close();
            return Err(ElecomError::Device(format!("レシーバーを開けません: {err}")));
        }
        if &desc_buf[4..4 + length] != CONFIG_DESCRIPTOR {
            let _ = transport.close();
            return Err(ElecomError::Device(
                "設定用 HID 記述子が一致しません".into(),
            ));
        }

        Ok(transport)
    }
}

fn map_open_error(err: std::io::Error) -> ElecomError {
    match err.raw_os_error() {
        Some(libc::EACCES) | Some(libc::EPERM) => ElecomError::Device(
            "アクセス権がありません。Ringo の設定を反映後、レシーバーを接続し直してください。"
                .into(),
        ),
        Some(libc::EAGAIN) => ElecomError::Device(
            "ほかの設定アプリがこのレシーバーを使用中です".into(),
        ),
        _ => ElecomError::Device(format!("レシーバーを開けません: {err}")),
    }
}

impl Drop for HidTransport {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

impl Transport for HidTransport {
    fn set_feature(&mut self, data: &[u8]) -> Result<(), ElecomError> {
        if data.len() != 64 {
            return Err(ElecomError::Transport("送信パケットの長さが不正です".into()));
        }
        let Some(fd) = self.fd else {
            return Err(ElecomError::Transport("デバイスが閉じています".into()));
        };
        let mut buf = data.to_vec();
        let rc = unsafe { libc::ioctl(fd, HIDIOCSFEATURE, buf.as_mut_ptr()) };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            return Err(ElecomError::Transport(format!(
                "レシーバーへの送信に失敗しました: {err}"
            )));
        }
        if rc != 64 {
            return Err(ElecomError::Transport(
                "送信パケットが途中で切れました".into(),
            ));
        }
        Ok(())
    }

    fn get_feature(&mut self) -> Result<Option<Vec<u8>>, ElecomError> {
        let Some(fd) = self.fd else {
            return Err(ElecomError::Transport("デバイスが閉じています".into()));
        };
        let mut buf = vec![0u8; 64];
        buf[0] = 6;
        let rc = unsafe { libc::ioctl(fd, HIDIOCGFEATURE, buf.as_mut_ptr()) };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EAGAIN) {
                return Ok(None);
            }
            return Err(ElecomError::Transport(format!(
                "レシーバーからの受信に失敗しました: {err}"
            )));
        }
        if rc == 64 {
            Ok(Some(buf))
        } else {
            Ok(None)
        }
    }

    fn close(&mut self) -> Result<(), ElecomError> {
        let mut errors = Vec::new();
        if let Some(fd) = self.fd.take() {
            if unsafe { libc::close(fd) } != 0 {
                errors.push(std::io::Error::last_os_error().to_string());
            }
        }
        if let Some(lfd) = self.lock_fd.take() {
            if unsafe { libc::close(lfd) } != 0 {
                errors.push(std::io::Error::last_os_error().to_string());
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(ElecomError::Transport(format!(
                "通信デバイスを閉じられません: {}",
                errors.join(" / ")
            )))
        }
    }
}

fn exchange<T: Transport, F, R>(
    transport: &mut T,
    timing: &TimingConfig,
    frame: &[u8],
    mut decode: F,
    read: bool,
) -> Result<R, ElecomError>
where
    F: FnMut(&[u8]) -> Result<Option<R>, ElecomError>,
{
    let deadline = Instant::now() + timing.lock_timeout;
    transport.set_feature(frame)?;
    let mut retry_at = Instant::now() + timing.retry_delay;
    let mut retries = 0usize;
    while Instant::now() < deadline {
        if !timing.poll_interval.is_zero() {
            thread::sleep(timing.poll_interval);
        }
        if let Some(response) = transport.get_feature()? {
            if response.len() == 64 {
                if let Some(value) = decode(&response)? {
                    return Ok(value);
                }
            }
        }
        let now = Instant::now();
        if read && retries < MAX_RETRIES && now >= retry_at && now < deadline {
            transport.set_feature(frame)?;
            retries += 1;
            retry_at = now + timing.retry_delay;
        }
    }
    Err(ElecomError::Transport(
        "マウスから応答がありません。電源と接続先を確認し、再読み込みしてください。".into(),
    ))
}

pub struct LowLevel<'a, T: Transport> {
    pub transport: &'a mut T,
    pub timing: TimingConfig,
}

impl<'a, T: Transport> LowLevel<'a, T> {
    pub fn new(transport: &'a mut T, timing: TimingConfig) -> Self {
        Self { transport, timing }
    }

    pub fn send(&mut self, cmd: u8, payload: &[u8]) -> Result<Vec<u8>, ElecomError> {
        if payload.len() > 59 {
            return Err(ElecomError::Transport(
                "レシーバーへの引数が長すぎます".into(),
            ));
        }
        let mut frame = vec![0u8; 64];
        frame[0] = 6;
        frame[1] = 4;
        frame[2..4].copy_from_slice(&((payload.len() + 1) as u16).to_le_bytes());
        frame[4] = cmd;
        frame[5..5 + payload.len()].copy_from_slice(payload);

        exchange(
            self.transport,
            &self.timing,
            &frame,
            |response| {
                if response[0..2] != [6, 4] || response[4] != cmd {
                    return Ok(None);
                }
                let length = u16::from_le_bytes(response[2..4].try_into().unwrap()) as usize;
                if !(1..=60).contains(&length) {
                    return Err(ElecomError::Transport(
                        "レシーバー応答の長さが不正です".into(),
                    ));
                }
                let result = response[5..4 + length].to_vec();
                if cmd == 0x16 && result.len() != 1 {
                    return Err(ElecomError::Transport("登録数の応答が不正です".into()));
                }
                if cmd == 0x17 {
                    if result.len() != 12 {
                        return Err(ElecomError::Transport("登録機器の応答が不正です".into()));
                    }
                    if result[..1] != *payload {
                        return Ok(None);
                    }
                }
                Ok(Some(result))
            },
            true,
        )
    }
}

#[derive(Debug, Clone)]
pub struct PairedDevice {
    pub slot: u8,
    pub addr_type: u8,
    pub mac: [u8; 6],
}

pub fn paired_devices<T: Transport>(low: &mut LowLevel<'_, T>) -> Result<Vec<PairedDevice>, ElecomError> {
    let resp = low.send(0x16, &[]).map_err(|_| {
        ElecomError::Device("ペアリング済みデバイスの取得に失敗しました".into())
    })?;
    if resp.len() != 1 {
        return Err(ElecomError::Device(
            "ペアリング済みデバイス情報の応答が不正です".into(),
        ));
    }
    let count = resp[0];
    if count > 7 {
        return Err(ElecomError::Device(
            "ペアリング済みデバイス数が範囲外です".into(),
        ));
    }
    let mut devices = Vec::new();
    for slot in 0..count {
        let resp = low.send(0x17, &[slot]).map_err(|_| {
            ElecomError::Device("ペアリング済みデバイス情報の取得に失敗しました".into())
        })?;
        if resp.len() != 12 {
            return Err(ElecomError::Device(
                "ペアリング済みデバイス情報の長さが不正です".into(),
            ));
        }
        let index = resp[0];
        let addr_type = resp[1];
        let mut mac = [0u8; 6];
        mac.copy_from_slice(&resp[2..8]);
        let pid = u16::from_le_bytes(resp[8..10].try_into().unwrap());
        let vid = u16::from_le_bytes(resp[10..12].try_into().unwrap());
        if index != slot {
            return Err(ElecomError::Device(
                "ペアリング済みデバイス情報のインデックスが一致しません".into(),
            ));
        }
        if addr_type > 1 {
            return Err(ElecomError::Device(
                "ペアリング済みデバイスのアドレス種別が不正です".into(),
            ));
        }
        if vid != 0x056E || pid != 0x01C7 {
            continue;
        }
        devices.push(PairedDevice {
            slot,
            addr_type,
            mac,
        });
    }
    Ok(devices)
}

pub struct Eahp<'a, T: Transport> {
    pub transport: &'a mut T,
    pub timing: TimingConfig,
    pub addr_type: u8,
    pub mac: [u8; 6],
    pub session: u32,
    pub owns_session: bool,
}

impl<'a, T: Transport> Eahp<'a, T> {
    pub fn new(transport: &'a mut T, timing: TimingConfig, addr_type: u8, mac: [u8; 6]) -> Self {
        Self {
            transport,
            timing,
            addr_type,
            mac,
            session: 0,
            owns_session: false,
        }
    }

    fn send_packet(&mut self, mode: u8, cmd: u16, args: &[u8]) -> Result<Vec<u8>, ElecomError> {
        if args.len() > 46 {
            return Err(ElecomError::Transport("マウスへの引数が長すぎます".into()));
        }
        let mut inner = [0u8; 53];
        inner[1] = mode;
        inner[3..5].copy_from_slice(&cmd.to_le_bytes());
        inner[5..5 + args.len()].copy_from_slice(args);
        let csum = checksum(&inner[..51]);
        inner[51..53].copy_from_slice(&csum.to_le_bytes());

        let mut frame = vec![0u8; 64];
        frame[0] = 6;
        frame[1] = 5;
        frame[2] = 60;
        frame[3] = 0;
        frame[4] = self.addr_type;
        frame[5..11].copy_from_slice(&self.mac);
        frame[11..64].copy_from_slice(&inner);

        let expected_hdr = frame[4..11].to_vec();
        exchange(
            self.transport,
            &self.timing,
            &frame,
            |response| {
                if response[0..2] != [6, 5] || response[4..11] != expected_hdr[..] {
                    return Ok(None);
                }
                let packet = &response[11..];
                if packet[1] != mode || u16::from_le_bytes(packet[3..5].try_into().unwrap()) != cmd
                {
                    return Ok(None);
                }
                if response[2..4] != [60, 0] || packet[2] != 0 {
                    return Err(ElecomError::Transport(
                        "マウス応答の形式が不正です".into(),
                    ));
                }
                let got_csum = u16::from_le_bytes(packet[51..53].try_into().unwrap());
                if got_csum != checksum(&packet[..51]) {
                    return Err(ElecomError::Transport(
                        "マウス応答のチェックサムが一致しません".into(),
                    ));
                }
                if packet[0] != 0 {
                    let label = match packet[0] {
                        1 => "処理中",
                        3 => "未初期化",
                        6 => "通信セッションの不一致",
                        7 => "チェックサム不一致",
                        11 => "プロファイル不正",
                        other => {
                            return Err(ElecomError::Device(format!(
                                "マウスが操作を拒否しました: {other}"
                            )));
                        }
                    };
                    return Err(ElecomError::Device(format!(
                        "マウスが操作を拒否しました: {label}"
                    )));
                }
                Ok(Some(packet.to_vec()))
            },
            mode == 0x80,
        )
    }

    fn session_value(&mut self) -> Result<u32, ElecomError> {
        let pkt = self.send_packet(0x80, 1, &[])?;
        Ok(u32::from_le_bytes(pkt[6..10].try_into().unwrap()))
    }

    pub fn fence(&mut self) -> Result<(), ElecomError> {
        if self.session_value()? != self.session || !self.owns_session {
            return Err(ElecomError::Device(
                "通信セッションが失われました。再読み込みしてください。".into(),
            ));
        }
        Ok(())
    }

    pub fn read(&mut self, cmd: u16, args: &[u8]) -> Result<Vec<u8>, ElecomError> {
        if cmd != 1 {
            self.fence()?;
        }
        self.send_packet(0x80, cmd, args)
    }

    pub fn write(&mut self, cmd: u16, args: &[u8]) -> Result<Vec<u8>, ElecomError> {
        if cmd != 1 {
            self.fence()?;
        }
        self.send_packet(0x40, cmd, args)
    }

    pub fn acquire_session(&mut self) -> Result<(), ElecomError> {
        if self.session_value()? != 0 {
            return Err(ElecomError::Device(
                "ほかのアプリがマウスを設定中です。終了してから再読み込みしてください。".into(),
            ));
        }
        let mut s: u32 = rand::thread_rng().gen();
        if s == 0 {
            s = 1;
        }
        self.session = s;
        self.owns_session = true;
        if let Err(exc) = (|| -> Result<(), ElecomError> {
            self.write(1, &self.session.to_le_bytes())?;
            if self.session_value()? != self.session {
                return Err(ElecomError::Device(
                    "通信セッションを取得できません".into(),
                ));
            }
            Ok(())
        })() {
            if let Err(cleanup) = self.release_session() {
                return Err(ElecomError::Device(format!(
                    "{exc} / セッションの解放にも失敗: {cleanup}"
                )));
            }
            return Err(exc);
        }
        Ok(())
    }

    pub fn release_session(&mut self) -> Result<(), ElecomError> {
        if !self.owns_session {
            return Ok(());
        }
        let current = self.session_value()?;
        if current == self.session {
            self.write(1, &0u32.to_le_bytes())?;
            if self.session_value()? != 0 {
                return Err(ElecomError::Device(
                    "通信セッションを解放できません".into(),
                ));
            }
        } else if current != 0 {
            return Err(ElecomError::Device(
                "通信セッションが別の所有者に変わりました".into(),
            ));
        }
        self.owns_session = false;
        self.session = 0;
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoverRecord {
    pub path: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub fn discover() -> Vec<DiscoverRecord> {
    let mut records = Vec::new();
    let Ok(entries) = fs::read_dir("/sys/class/hidraw") else {
        return records;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|x| x.path())).collect();
    paths.sort();

    for p in paths {
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let raw_path = format!("/dev/{name}");
        let uevent = match fs::read_to_string(p.join("device").join("uevent")) {
            Ok(u) => u,
            Err(exc) => {
                records.push(DiscoverRecord {
                    path: raw_path,
                    label: "レシーバーの確認に失敗".into(),
                    error: Some(format!("sysfs 読み取りに失敗しました: {exc}")),
                });
                continue;
            }
        };
        let hid_id = uevent
            .lines()
            .find_map(|l| l.strip_prefix("HID_ID="))
            .map(str::to_string);
        if hid_id.as_deref() != Some(HID_ID) {
            continue;
        }
        let rd = match fs::read(p.join("device").join("report_descriptor")) {
            Ok(bytes) => bytes,
            Err(exc) => {
                records.push(DiscoverRecord {
                    path: raw_path,
                    label: "レシーバーの確認に失敗".into(),
                    error: Some(format!("sysfs 読み取りに失敗しました: {exc}")),
                });
                continue;
            }
        };
        if rd != CONFIG_DESCRIPTOR {
            continue;
        }
        match HidTransport::open(&raw_path).and_then(|mut t| {
            let mut low = LowLevel::new(&mut t, TimingConfig::default());
            let paired = paired_devices(&mut low);
            let close_res = t.close();
            paired.and_then(|devs| close_res.map(|()| devs))
        }) {
            Ok(paired) => {
                for child in paired {
                    records.push(DiscoverRecord {
                        path: format!("/dev/{name}@{}", hex::encode(child.mac)),
                        label: format!("IST PLUS · Bridge E（登録 {}）", child.slot + 1),
                        error: None,
                    });
                }
            }
            Err(exc) => {
                records.push(DiscoverRecord {
                    path: raw_path,
                    label: "ELECOM Bridge E（接続・アクセス権を確認）".into(),
                    error: Some(format!("レシーバーの列挙に失敗しました: {exc}")),
                });
            }
        }
    }

    let mut counts: HashMap<String, usize> = HashMap::new();
    for r in &records {
        *counts.entry(r.label.clone()).or_default() += 1;
    }
    for r in &mut records {
        if counts.get(&r.label).copied().unwrap_or(0) > 1 {
            let suffix = r
                .path
                .rsplit_once('@')
                .map(|(_, m)| m)
                .unwrap_or(&r.path);
            let tail = if suffix.len() >= 4 {
                &suffix[suffix.len() - 4..]
            } else {
                suffix
            };
            r.label = format!("{} · {tail}", r.label);
        }
    }
    records
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawButton {
    pub default_method: u8,
    pub default_function: u16,
    pub custom_method: u8,
    pub custom_function: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileSnapshot {
    pub profile: u8,
    pub dpi: u16,
    pub dpi_list: Vec<u16>,
    pub raw_buttons: Vec<RawButton>,
    pub buttons: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub device: String,
    pub firmware: String,
    pub active_profile: u8,
    pub profiles: Vec<ProfileSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MouseState {
    pub profile: u8,
    pub dpi: u16,
    pub dpi_list: Vec<u16>,
    pub raw_buttons: Vec<RawButton>,
    pub buttons: Vec<String>,
    pub model: String,
    pub firmware: String,
    pub battery: u8,
    pub device: String,
    pub slot: u8,
    pub active_profile: u8,
    pub write_supported: bool,
    pub available_actions: Vec<String>,
    pub available_dpi: Vec<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup_path: Option<String>,
}

pub fn validate_backup_dir(path: &Path) -> Result<PathBuf, ElecomError> {
    let st = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(path).map_err(|_| {
                ElecomError::Backend("バックアップディレクトリの確認に失敗しました".into())
            })?;
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
            fs::symlink_metadata(path).map_err(|_| {
                ElecomError::Backend("バックアップディレクトリの確認に失敗しました".into())
            })?
        }
        Err(_) => {
            return Err(ElecomError::Backend(
                "バックアップディレクトリの確認に失敗しました".into(),
            ))
        }
    };
    if st.file_type().is_symlink() {
        return Err(ElecomError::Backend(
            "バックアップディレクトリにシンボリックリンクは使えません".into(),
        ));
    }
    if !st.is_dir() {
        return Err(ElecomError::Backend(
            "バックアップディレクトリがディレクトリではありません".into(),
        ));
    }
    let uid = unsafe { libc::getuid() };
    if st.uid() != uid {
        return Err(ElecomError::Backend(
            "バックアップディレクトリの所有者が不正です".into(),
        ));
    }
    if (st.mode() & 0o077) != 0 {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(|_| {
            ElecomError::Backend("バックアップディレクトリの権限設定に失敗しました".into())
        })?;
    }
    Ok(path.to_path_buf())
}

pub fn save_json<T: Serialize>(path: &Path, data: &T) -> Result<String, ElecomError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .map_err(|_| ElecomError::Backend("保存先ディレクトリの作成に失敗しました".into()))?;
    let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
    let st = fs::symlink_metadata(parent)
        .map_err(|_| ElecomError::Backend("保存先ディレクトリの確認に失敗しました".into()))?;
    if st.file_type().is_symlink() {
        return Err(ElecomError::Backend(
            "保存先ディレクトリにシンボリックリンクは使えません".into(),
        ));
    }
    if !st.is_dir() {
        return Err(ElecomError::Backend(
            "保存先ディレクトリがディレクトリではありません".into(),
        ));
    }
    let uid = unsafe { libc::getuid() };
    if st.uid() != uid {
        return Err(ElecomError::Backend(
            "保存先ディレクトリの所有者が不正です".into(),
        ));
    }

    let rand_hex: u32 = rand::thread_rng().gen();
    let tmp_path = parent.join(format!(".tmp_{}_{:08x}.json", std::process::id(), rand_hex));
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp_path)
        .map_err(|_| ElecomError::Backend("一時ファイルの作成に失敗しました".into()))?;

    let write_res = (|| -> Result<(), std::io::Error> {
        let mut f = file;
        let json = serde_json::to_string_pretty(data)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
        f.write_all(json.as_bytes())?;
        f.flush()?;
        f.sync_all()?;
        Ok(())
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
        return Err(ElecomError::Backend("JSON保存に失敗しました".into()));
    }
    if fs::rename(&tmp_path, path).is_err() {
        let _ = fs::remove_file(&tmp_path);
        return Err(ElecomError::Backend("JSON保存に失敗しました".into()));
    }
    if let Ok(dir_fd) = File::open(parent) {
        let _ = dir_fd.sync_all();
    }
    Ok(path.to_string_lossy().into_owned())
}

#[derive(Clone)]
enum OpKind {
    Button(usize, (u8, u16), (u8, u16)),
    Dpi(Vec<u16>, Vec<u16>),
    Active(u8, u8),
}

pub struct Controller<T: Transport> {
    transport: Option<T>,
    timing: TimingConfig,
    addr_type: u8,
    mac: [u8; 6],
    session: u32,
    owns_session: bool,
    pub device: String,
    pub slot: u8,
    pub firmware: String,
    pub write_supported: bool,
    pub available_actions: Vec<String>,
    pub available_dpi: Vec<u16>,
    #[cfg(test)]
    pub fail_write_pair_calls: Option<(usize, String)>,
    #[cfg(test)]
    write_pair_counter: usize,
}

impl Controller<HidTransport> {
    pub fn open_path(device: &str) -> Result<Self, ElecomError> {
        Self::open_with(device, HidTransport::open, TimingConfig::default())
    }
}

impl<T: Transport> Controller<T> {
    pub fn open_with<F>(
        device: &str,
        transport_factory: F,
        timing: TimingConfig,
    ) -> Result<Self, ElecomError>
    where
        F: FnOnce(&str) -> Result<T, ElecomError>,
    {
        let re = Regex::new(r"^(/dev/hidraw[0-9]+)(?:@([0-9a-f]{12}))?$").unwrap();
        let caps = re
            .captures(device)
            .ok_or_else(|| ElecomError::Device("デバイス指定が不正です".into()))?;
        let path = caps[1].to_string();
        let target_mac = caps.get(2).map(|m| m.as_str().to_string());

        let mut transport = transport_factory(&path)?;
        let res = (|| -> Result<Self, ElecomError> {
            let mut choices = {
                let mut low = LowLevel::new(&mut transport, timing.clone());
                paired_devices(&mut low)?
            };
            if let Some(ref tm) = target_mac {
                choices.retain(|d| hex::encode(d.mac) == *tm);
            }
            if choices.len() != 1 {
                return Err(ElecomError::Device(
                    "対象を1台に特定できません。機器一覧を更新してください。".into(),
                ));
            }
            let chosen = choices.remove(0);
            let full_device = format!("{path}@{}", hex::encode(chosen.mac));
            let mut eahp = Eahp::new(&mut transport, timing.clone(), chosen.addr_type, chosen.mac);
            eahp.acquire_session()?;

            let info_pkt = eahp.read(0x103, &[0])?;
            let vid = u16::from_le_bytes(info_pkt[5..7].try_into().unwrap());
            let pid = u16::from_le_bytes(info_pkt[7..9].try_into().unwrap());
            if (vid, pid) != (0x056e, 0x01c7) {
                let _ = eahp.release_session();
                return Err(ElecomError::Device(
                    "対象マウスは IST PLUS ではありません".into(),
                ));
            }
            let fw_major = u16::from_le_bytes(info_pkt[17..19].try_into().unwrap());
            let fw_minor = u16::from_le_bytes(info_pkt[19..21].try_into().unwrap());
            let fw_patch = u16::from_le_bytes(info_pkt[21..23].try_into().unwrap());
            let firmware = format!("{fw_major}.{fw_minor}.{fw_patch}");
            let write_supported = firmware == "1.2.0";

            if eahp.read(0x1102, &[])?[5] != 3 {
                let _ = eahp.release_session();
                return Err(ElecomError::Device(
                    "プロファイル数が想定と異なります".into(),
                ));
            }

            let size_pkt = eahp.read(0x1001, &[1, 0, 0])?;
            let size = u16::from_le_bytes(size_pkt[5..7].try_into().unwrap()) as usize;
            if size == 0 || size > 4096 || size % 2 != 0 {
                let _ = eahp.release_session();
                return Err(ElecomError::Device(
                    "対応機能の一覧サイズが不正です".into(),
                ));
            }
            let mut ids: Vec<u16> = Vec::new();
            while ids.len() * 2 < size {
                let mut req = [0u8; 3];
                req[0] = 2;
                req[1..3].copy_from_slice(&(ids.len() as u16).to_le_bytes());
                let packet = eahp.read(0x1001, &req)?;
                let length = u16::from_le_bytes(packet[5..7].try_into().unwrap()) as usize;
                if length == 0 || length > 44 || length % 2 != 0 || ids.len() * 2 + length > size {
                    let _ = eahp.release_session();
                    return Err(ElecomError::Device("対応機能の一覧が不正です".into()));
                }
                for chunk in packet[7..7 + length].chunks_exact(2) {
                    ids.push(u16::from_le_bytes(chunk.try_into().unwrap()));
                }
            }
            let available_actions: Vec<String> = ACTIONS
                .iter()
                .filter(|a| a.function_id == 0 || ids.contains(&a.function_id))
                .map(|a| a.key.to_string())
                .collect();

            let dpi_pkt = eahp.read(0x2103, &[3, 0])?;
            let length = dpi_pkt[5] as usize;
            if length == 0 || length > 42 || length % 6 != 0 {
                let _ = eahp.release_session();
                return Err(ElecomError::Device("対応 DPI の範囲が不正です".into()));
            }
            let mut values = BTreeSet::new();
            for offset in (6..6 + length).step_by(6) {
                let start = u16::from_le_bytes(dpi_pkt[offset..offset + 2].try_into().unwrap());
                let step = u16::from_le_bytes(dpi_pkt[offset + 2..offset + 4].try_into().unwrap());
                let count = u16::from_le_bytes(dpi_pkt[offset + 4..offset + 6].try_into().unwrap());
                if step == 0 || count == 0 || count > 256 {
                    let _ = eahp.release_session();
                    return Err(ElecomError::Device("対応 DPI の刻み幅が不正です".into()));
                }
                for i in 0..count {
                    values.insert(start + step * i);
                }
            }
            if values.len() > 300 || !values.iter().all(|&v| valid_dpi(v)) {
                let _ = eahp.release_session();
                return Err(ElecomError::Device("未対応の DPI 範囲です".into()));
            }
            let available_dpi: Vec<u16> = values.into_iter().collect();

            let session = eahp.session;
            let owns_session = eahp.owns_session;
            Ok(Self {
                transport: Some(transport),
                timing,
                addr_type: chosen.addr_type,
                mac: chosen.mac,
                session,
                owns_session,
                device: full_device,
                slot: chosen.slot,
                firmware,
                write_supported,
                available_actions,
                available_dpi,
                #[cfg(test)]
                fail_write_pair_calls: None,
                #[cfg(test)]
                write_pair_counter: 0,
            })
        })();
        res
    }

    fn with_eahp<R, F>(&mut self, f: F) -> Result<R, ElecomError>
    where
        F: FnOnce(&mut Eahp<'_, T>) -> Result<R, ElecomError>,
    {
        let transport = self
            .transport
            .as_mut()
            .ok_or_else(|| ElecomError::Backend("デバイスは閉じています".into()))?;
        let mut eahp = Eahp {
            transport,
            timing: self.timing.clone(),
            addr_type: self.addr_type,
            mac: self.mac,
            session: self.session,
            owns_session: self.owns_session,
        };
        let out = f(&mut eahp);
        self.session = eahp.session;
        self.owns_session = eahp.owns_session;
        out
    }

    pub fn close(&mut self) -> Result<(), ElecomError> {
        let mut errors = Vec::new();
        if self.transport.is_some() && self.owns_session {
            if let Err(e) = self.with_eahp(|eahp| eahp.release_session()) {
                errors.push(e.to_string());
            }
        }
        if let Some(mut t) = self.transport.take() {
            if let Err(e) = t.close() {
                errors.push(e.to_string());
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(ElecomError::Backend(format!(
                "通信の終了に失敗: {}",
                errors.join(" / ")
            )))
        }
    }

    fn profile_number(profile: u8) -> Result<u8, ElecomError> {
        if !(1..=3).contains(&profile) {
            return Err(ElecomError::Value(
                "プロファイルは 1〜3 で指定してください".into(),
            ));
        }
        Ok(profile - 1)
    }

    fn active(&mut self) -> Result<u8, ElecomError> {
        let val = self.with_eahp(|e| e.read(0x2801, &[]))?[5];
        if val > 2 {
            return Err(ElecomError::Device(
                "使用中のプロファイル番号が不正です".into(),
            ));
        }
        Ok(val + 1)
    }

    fn pair(&mut self, profile: u8, index: u8) -> Result<RawButton, ElecomError> {
        let p = Self::profile_number(profile)?;
        let pkt = self.with_eahp(|e| e.read(0x1101, &[1, p, index]))?;
        Ok(RawButton {
            default_method: pkt[5],
            default_function: u16::from_le_bytes(pkt[6..8].try_into().unwrap()),
            custom_method: pkt[8],
            custom_function: u16::from_le_bytes(pkt[9..11].try_into().unwrap()),
        })
    }

    fn effective(raw: &RawButton) -> (u8, u16) {
        if raw.custom_function != 0 {
            (raw.custom_method, raw.custom_function)
        } else {
            (raw.default_method, raw.default_function)
        }
    }

    fn key_for(raw: &RawButton) -> String {
        if raw.custom_function == 0 {
            return "default".to_string();
        }
        for a in ACTIONS {
            if (a.function_id, a.method) == (raw.custom_function, raw.custom_method) {
                return a.key.to_string();
            }
        }
        format!("raw:{}:{}", raw.custom_method, raw.custom_function)
    }

    fn dpi_values(&mut self, profile: u8) -> Result<(u16, Vec<u16>), ElecomError> {
        let p = Self::profile_number(profile)?;
        let pkt = self.with_eahp(|e| e.read(0x2a03, &[p]))?;
        if pkt[5] != p {
            return Err(ElecomError::Device(
                "DPI 応答のプロファイルが一致しません".into(),
            ));
        }
        let dpi = u16::from_le_bytes(pkt[6..8].try_into().unwrap());
        let pkt2 = self.with_eahp(|e| e.read(0x2a04, &[p]))?;
        let count = pkt2[5] as usize;
        if !(1..=10).contains(&count) {
            return Err(ElecomError::Device("DPI の設定数が不正です".into()));
        }
        let mut values = Vec::with_capacity(count);
        for i in 0..count {
            let off = 7 + 2 * i;
            values.push(u16::from_le_bytes(pkt2[off..off + 2].try_into().unwrap()));
        }
        if !values.contains(&dpi) {
            return Err(ElecomError::Device(
                "現在の DPI と設定一覧が一致しません".into(),
            ));
        }
        Ok((dpi, values))
    }

    fn read_profile(&mut self, profile: u8) -> Result<ProfileSnapshot, ElecomError> {
        let (dpi, dpi_list) = self.dpi_values(profile)?;
        let mut raw_buttons = Vec::with_capacity(5);
        let mut buttons = Vec::with_capacity(5);
        for i in 0..5 {
            let raw = self.pair(profile, i)?;
            buttons.push(Self::key_for(&raw));
            raw_buttons.push(raw);
        }
        Ok(ProfileSnapshot {
            profile,
            dpi,
            dpi_list,
            raw_buttons,
            buttons,
        })
    }

    pub fn read_state(&mut self, profile: Option<u8>) -> Result<MouseState, ElecomError> {
        let active = self.active()?;
        let selected = profile.unwrap_or(active);
        Self::profile_number(selected)?;
        let battery = self.with_eahp(|e| e.read(0x105, &[]))?[5];
        if battery > 100 {
            return Err(ElecomError::Device(
                "電池残量の応答が不正です".into(),
            ));
        }
        let prof = self.read_profile(selected)?;
        Ok(MouseState {
            profile: prof.profile,
            dpi: prof.dpi,
            dpi_list: prof.dpi_list,
            raw_buttons: prof.raw_buttons,
            buttons: prof.buttons,
            model: "IST PLUS".into(),
            firmware: self.firmware.clone(),
            battery,
            device: self.device.clone(),
            slot: self.slot,
            active_profile: active,
            write_supported: self.write_supported,
            available_actions: self.available_actions.clone(),
            available_dpi: self.available_dpi.clone(),
            backup_path: None,
        })
    }

    pub fn snapshot(&mut self) -> Result<Snapshot, ElecomError> {
        let active = self.active()?;
        let mut profiles = Vec::with_capacity(3);
        for p in 1..=3 {
            profiles.push(self.read_profile(p)?);
        }
        Ok(Snapshot {
            device: self.device.clone(),
            firmware: self.firmware.clone(),
            active_profile: active,
            profiles,
        })
    }

    fn write_pair(
        &mut self,
        profile: u8,
        index: u8,
        method: u8,
        function: u16,
    ) -> Result<(), ElecomError> {
        #[cfg(test)]
        {
            self.write_pair_counter += 1;
            if let Some((fail_at, ref msg)) = self.fail_write_pair_calls {
                if self.write_pair_counter == fail_at {
                    return Err(ElecomError::Transport(msg.clone()));
                }
            }
        }
        let p = Self::profile_number(profile)?;
        let session = self.session;
        let mut args = Vec::with_capacity(10);
        args.extend_from_slice(&session.to_le_bytes());
        args.push(1);
        args.push(p);
        args.push(index);
        args.push(method);
        args.extend_from_slice(&function.to_le_bytes());
        self.with_eahp(|e| e.write(0x1901, &args))?;
        let actual = self.pair(profile, index)?;
        if (actual.custom_method, actual.custom_function) != (method, function) {
            return Err(ElecomError::Device(
                "ボタン割り当ての保存を確認できません".into(),
            ));
        }
        Ok(())
    }

    fn write_dpi(&mut self, profile: u8, values: &[u16]) -> Result<(), ElecomError> {
        let p = Self::profile_number(profile)?;
        let session = self.session;
        let mut args_2a04 = Vec::with_capacity(6 + values.len() * 2);
        args_2a04.extend_from_slice(&session.to_le_bytes());
        args_2a04.push(p);
        args_2a04.push(values.len() as u8);
        for &v in values {
            args_2a04.extend_from_slice(&v.to_le_bytes());
        }
        self.with_eahp(|e| e.write(0x2a04, &args_2a04))?;
        let mut args_2a03 = Vec::with_capacity(6);
        args_2a03.extend_from_slice(&session.to_le_bytes());
        args_2a03.push(p);
        args_2a03.push(0);
        self.with_eahp(|e| e.write(0x2a03, &args_2a03))?;
        if self.dpi_values(profile)? != (values[0], values.to_vec()) {
            return Err(ElecomError::Device("DPI の保存を確認できません".into()));
        }
        Ok(())
    }

    fn activate(&mut self, profile: u8) -> Result<(), ElecomError> {
        let p = Self::profile_number(profile)?;
        let session = self.session;
        let mut args = Vec::with_capacity(5);
        args.extend_from_slice(&session.to_le_bytes());
        args.push(p);
        self.with_eahp(|e| e.write(0x2801, &args))?;
        if self.active()? != profile {
            return Err(ElecomError::Device(
                "プロファイルの切り替えを確認できません".into(),
            ));
        }
        Ok(())
    }

    pub fn apply(
        &mut self,
        profile: u8,
        dpi: u16,
        buttons: &[String],
        expected_state: Option<&MouseState>,
    ) -> Result<MouseState, ElecomError> {
        Self::profile_number(profile)?;
        if !self.write_supported {
            return Err(ElecomError::Value(
                "このファームウェアへの書き込みは未対応です".into(),
            ));
        }
        if !valid_dpi(dpi) || !self.available_dpi.contains(&dpi) {
            return Err(ElecomError::Value(
                "対応する DPI を指定してください（100〜950 は50刻み、1000〜4000 は100刻み）"
                    .into(),
            ));
        }
        if buttons.len() != 5 {
            return Err(ElecomError::Value(
                "5つのボタン割り当てを指定してください".into(),
            ));
        }
        let current = self.read_state(Some(profile))?;
        if let Some(exp) = expected_state {
            if current.device != exp.device
                || current.profile != exp.profile
                || current.dpi != exp.dpi
                || current.dpi_list != exp.dpi_list
                || current.raw_buttons != exp.raw_buttons
            {
                return Err(ElecomError::Value(
                    "読み込み後に設定が変わりました。再読み込みしてから編集してください。".into(),
                ));
            }
        }

        let mut targets: Vec<(u8, u16)> = Vec::with_capacity(5);
        let mut effective_list: Vec<(u8, u16)> = Vec::with_capacity(5);
        for ((key, old_key), raw) in buttons
            .iter()
            .zip(current.buttons.iter())
            .zip(current.raw_buttons.iter())
        {
            let old = (raw.custom_method, raw.custom_function);
            let target = if key == old_key {
                old
            } else if let Some((function, method)) = action_code(key) {
                if self.available_actions.contains(key) {
                    let t = (method, function);
                    if key != "default" && t == Self::effective(raw) {
                        old
                    } else {
                        t
                    }
                } else {
                    return Err(ElecomError::Value(format!(
                        "未対応の割り当てです: {key}"
                    )));
                }
            } else {
                return Err(ElecomError::Value(format!(
                    "未対応の割り当てです: {key}"
                )));
            };
            targets.push(target);
            effective_list.push(if target.1 != 0 {
                target
            } else {
                (raw.default_method, raw.default_function)
            });
        }
        if !effective_list.contains(&(3, 1)) {
            return Err(ElecomError::Value(
                "左クリックを少なくとも1つのボタンに残してください".into(),
            ));
        }
        if dpi != current.dpi && current.dpi_list.len() != 1 {
            return Err(ElecomError::Value(
                "複数 DPI の設定があるため、DPI の変更はできません".into(),
            ));
        }

        let mut operations: Vec<OpKind> = Vec::new();
        for (i, &target) in targets.iter().enumerate() {
            let raw = &current.raw_buttons[i];
            let old = (raw.custom_method, raw.custom_function);
            if target != old {
                operations.push(OpKind::Button(i, target, old));
            }
        }
        operations.sort_by_key(|op| match op {
            OpKind::Button(idx, _, _) => effective_list[*idx] != (3, 1),
            _ => true,
        });
        if dpi != current.dpi {
            operations.push(OpKind::Dpi(vec![dpi], current.dpi_list.clone()));
        }
        if profile != current.active_profile {
            operations.push(OpKind::Active(profile, current.active_profile));
        }
        if operations.is_empty() {
            return Ok(current);
        }

        let snapshot = self.snapshot()?;
        let original = &snapshot.profiles[(profile - 1) as usize];
        if original.dpi != current.dpi
            || original.dpi_list != current.dpi_list
            || original.raw_buttons != current.raw_buttons
            || snapshot.active_profile != current.active_profile
        {
            return Err(ElecomError::Value(
                "保存前に設定が変わりました。再読み込みしてください。".into(),
            ));
        }

        let root = env::var("XDG_STATE_HOME")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let home = env::var("HOME").unwrap_or_else(|_| "/tmp".into());
                PathBuf::from(home).join(".local/state")
            });
        let directory = validate_backup_dir(&root.join("elecom-mouse").join("backups"))?;
        let ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let token_hex: u32 = rand::thread_rng().gen();
        let backup = save_json(
            &directory.join(format!("{ns}-{:06x}.json", token_hex & 0xFFFFFF)),
            &snapshot,
        )?;

        let mut attempted: Vec<OpKind> = Vec::new();
        let perform = |ctrl: &mut Self, op: &OpKind, restore: bool| -> Result<(), ElecomError> {
            match op {
                OpKind::Button(idx, new_v, old_v) => {
                    let val = if restore { *old_v } else { *new_v };
                    if restore {
                        let mut actual = Vec::with_capacity(5);
                        for i in 0..5 {
                            actual.push(ctrl.pair(profile, i)?);
                        }
                        let desired = if val.1 != 0 {
                            val
                        } else {
                            (
                                actual[*idx].default_method,
                                actual[*idx].default_function,
                            )
                        };
                        let remaining_has_left = actual
                            .iter()
                            .enumerate()
                            .filter(|(i, _)| i != idx)
                            .any(|(_, raw)| Self::effective(raw) == (3, 1));
                        if desired != (3, 1) && !remaining_has_left {
                            return Err(ElecomError::Device(
                                "左クリックを失わないよう、このボタンの復元を中止しました".into(),
                            ));
                        }
                    }
                    ctrl.write_pair(profile, *idx as u8, val.0, val.1)
                }
                OpKind::Dpi(new_v, old_v) => {
                    let val = if restore { old_v } else { new_v };
                    ctrl.write_dpi(profile, val)
                }
                OpKind::Active(new_v, old_v) => {
                    let val = if restore { *old_v } else { *new_v };
                    ctrl.activate(val)
                }
            }
        };

        let apply_res: Result<MouseState, ElecomError> = (|| {
            for op in &operations {
                attempted.push(op.clone());
                perform(self, op, false)?;
            }
            let mut result = self.read_state(Some(profile))?;
            result.backup_path = Some(backup.clone());
            Ok(result)
        })();

        match apply_res {
            Ok(res) => Ok(res),
            Err(exc) => {
                let mut errors = Vec::new();
                for op in attempted.iter().rev() {
                    if let Err(err) = perform(self, op, true) {
                        errors.push(err.to_string());
                    }
                }
                let recovery = if errors.is_empty() {
                    "元の設定への復元を確認しました。".to_string()
                } else {
                    format!("復元にも失敗しました: {}", errors.join(" / "))
                };
                Err(ElecomError::Backend(format!(
                    "保存に失敗しました: {exc} / {recovery} バックアップ: {backup}"
                )))
            }
        }
    }
}

impl<T: Transport> Drop for Controller<T> {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

pub fn parse_buttons(
    button_args: &[String],
    existing_buttons: &[String],
) -> Result<Vec<String>, ElecomError> {
    let mut buttons = existing_buttons.to_vec();
    let mut seen = HashSet::new();
    for item in button_args {
        let Some((index_text, action)) = item.split_once('=') else {
            return Err(ElecomError::Value(
                "--button は INDEX=ACTION で指定してください。".into(),
            ));
        };
        let index: usize = index_text.parse().map_err(|_| {
            ElecomError::Value("--button の INDEX は整数にしてください。".into())
        })?;
        if !(1..=5).contains(&index) {
            return Err(ElecomError::Value(
                "--button の INDEX は 1 から 5 にしてください。".into(),
            ));
        }
        if !seen.insert(index) {
            return Err(ElecomError::Value(format!(
                "--button の INDEX {index} が重複しています。"
            )));
        }
        if action_label(action).is_none() && action != existing_buttons[index - 1] {
            return Err(ElecomError::Value(format!(
                "未知のアクションです: {action}"
            )));
        }
        buttons[index - 1] = action.to_string();
    }
    Ok(buttons)
}

pub fn select_device(explicit: Option<&str>) -> Result<String, ElecomError> {
    if let Some(d) = explicit {
        return Ok(d.to_string());
    }
    let records = discover();
    let good: Vec<&DiscoverRecord> = records.iter().filter(|r| r.error.is_none()).collect();
    let bad: Vec<&DiscoverRecord> = records.iter().filter(|r| r.error.is_some()).collect();
    if let Some(b) = bad.first() {
        return Err(ElecomError::Device(format!(
            "レシーバーの確認に失敗しました: {}",
            b.error.as_deref().unwrap_or("")
        )));
    }
    if good.is_empty() {
        return Err(ElecomError::Device(
            "対応するレシーバーが見つかりません。".into(),
        ));
    }
    if good.len() != 1 {
        return Err(ElecomError::Device(
            "対象が複数見つかりました。--device で指定してください。".into(),
        ));
    }
    Ok(good[0].path.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    const MAC: [u8; 6] = [1, 2, 3, 4, 5, 6];

    fn token() -> String {
        format!("/dev/hidraw99@{}", hex::encode(MAC))
    }

    #[derive(Clone)]
    struct ProfileMem {
        dpi: Vec<u16>,
        buttons: [[u16; 4]; 5], // [default_method, default_fn, custom_method, custom_fn]
    }

    struct HardwareState {
        session: u32,
        active: u8,
        closed: bool,
        profiles: Vec<ProfileMem>,
        ids: Vec<u16>,
        reply: Option<Vec<u8>>,
        writes: Vec<(u16, Vec<u8>)>,
        frames: Vec<Vec<u8>>,
        fail_command: Option<u16>,
        failure_count: usize,
        firmware: (u16, u16, u16),
    }

    impl HardwareState {
        fn new() -> Self {
            let mut buttons = [[0u16; 4]; 5];
            for (i, f) in [1, 2, 3, 4, 7].into_iter().enumerate() {
                buttons[i] = [3, f, 1, 0];
            }
            let p = ProfileMem {
                dpi: vec![500],
                buttons,
            };
            Self {
                session: 0,
                active: 0,
                closed: false,
                profiles: vec![p.clone(), p.clone(), p],
                ids: vec![1, 2, 3, 4, 7, 20, 22, 57],
                reply: None,
                writes: Vec::new(),
                frames: Vec::new(),
                fail_command: None,
                failure_count: 0,
                firmware: (1, 2, 0),
            }
        }
    }

    struct MockHardware(Rc<RefCell<HardwareState>>);

    impl Transport for MockHardware {
        fn close(&mut self) -> Result<(), ElecomError> {
            self.0.borrow_mut().closed = true;
            Ok(())
        }
        fn get_feature(&mut self) -> Result<Option<Vec<u8>>, ElecomError> {
            Ok(self.0.borrow().reply.clone())
        }
        fn set_feature(&mut self, frame: &[u8]) -> Result<(), ElecomError> {
            assert_eq!(frame.len(), 64);
            let mut hw = self.0.borrow_mut();
            hw.frames.push(frame.to_vec());
            if frame[1] == 4 {
                let cmd = frame[4];
                let data: Vec<u8> = match cmd {
                    0x16 => vec![1],
                    0x17 => {
                        assert_eq!(frame[5], 0);
                        let mut d = Vec::new();
                        d.push(0);
                        d.push(1);
                        d.extend_from_slice(&MAC);
                        d.extend_from_slice(&0x01c7u16.to_le_bytes());
                        d.extend_from_slice(&0x056eu16.to_le_bytes());
                        d
                    }
                    _ => panic!("unexpected low cmd {cmd:#x}"),
                };
                let mut reply = vec![0u8; 64];
                reply[0] = 6;
                reply[1] = 4;
                reply[2..4].copy_from_slice(&((data.len() + 1) as u16).to_le_bytes());
                reply[4] = cmd;
                reply[5..5 + data.len()].copy_from_slice(&data);
                hw.reply = Some(reply);
                return Ok(());
            }
            assert_eq!(&frame[..5], &[6, 5, 60, 0, 1]);
            assert_eq!(&frame[5..11], &MAC);
            let inner = &frame[11..64];
            assert_eq!(
                u16::from_le_bytes(inner[51..53].try_into().unwrap()),
                checksum(&inner[..51])
            );
            let mode = inner[1];
            let cmd = u16::from_le_bytes(inner[3..5].try_into().unwrap());
            let args = &inner[5..51];
            let mut out = [0u8; 53];
            out[1] = mode;
            out[3..5].copy_from_slice(&cmd.to_le_bytes());
            if cmd != 1 {
                assert_ne!(hw.session, 0);
            }
            if mode == 0x80 {
                match cmd {
                    1 => {
                        out[5] = u8::from(hw.session != 0);
                        out[6..10].copy_from_slice(&hw.session.to_le_bytes());
                    }
                    0x103 => {
                        out[5..7].copy_from_slice(&0x056eu16.to_le_bytes());
                        out[7..9].copy_from_slice(&0x01c7u16.to_le_bytes());
                        out[9..11].copy_from_slice(&2u16.to_le_bytes());
                        out[17..19].copy_from_slice(&hw.firmware.0.to_le_bytes());
                        out[19..21].copy_from_slice(&hw.firmware.1.to_le_bytes());
                        out[21..23].copy_from_slice(&hw.firmware.2.to_le_bytes());
                        out[23] = 11;
                    }
                    0x105 => out[5] = 100,
                    0x1102 => out[5] = 3,
                    0x1001 => {
                        if args[0] == 1 {
                            out[5..7].copy_from_slice(&((hw.ids.len() * 2) as u16).to_le_bytes());
                        } else {
                            let offset = u16::from_le_bytes(args[1..3].try_into().unwrap()) as usize;
                            let end = (offset + 22).min(hw.ids.len());
                            let chunk = &hw.ids[offset..end];
                            out[5..7]
                                .copy_from_slice(&((chunk.len() * 2) as u16).to_le_bytes());
                            for (i, &fid) in chunk.iter().enumerate() {
                                out[7 + i * 2..9 + i * 2].copy_from_slice(&fid.to_le_bytes());
                            }
                        }
                    }
                    0x2103 => {
                        out[5] = 12;
                        out[6..8].copy_from_slice(&100u16.to_le_bytes());
                        out[8..10].copy_from_slice(&50u16.to_le_bytes());
                        out[10..12].copy_from_slice(&18u16.to_le_bytes());
                        out[12..14].copy_from_slice(&1000u16.to_le_bytes());
                        out[14..16].copy_from_slice(&100u16.to_le_bytes());
                        out[16..18].copy_from_slice(&31u16.to_le_bytes());
                    }
                    0x2801 => out[5] = hw.active,
                    0x2a03 => {
                        let p = args[0] as usize;
                        out[5] = p as u8;
                        out[6..8].copy_from_slice(&hw.profiles[p].dpi[0].to_le_bytes());
                    }
                    0x2a04 => {
                        let p = args[0] as usize;
                        let vals = &hw.profiles[p].dpi;
                        out[5] = vals.len() as u8;
                        for (i, &v) in vals.iter().enumerate() {
                            out[7 + 2 * i..9 + 2 * i].copy_from_slice(&v.to_le_bytes());
                        }
                    }
                    0x1101 => {
                        assert_eq!(args[0], 1);
                        let p = args[1] as usize;
                        let idx = args[2] as usize;
                        let b = hw.profiles[p].buttons[idx];
                        out[5] = b[0] as u8;
                        out[6..8].copy_from_slice(&b[1].to_le_bytes());
                        out[8] = b[2] as u8;
                        out[9..11].copy_from_slice(&b[3].to_le_bytes());
                    }
                    _ => panic!("unexpected read {cmd:#x}"),
                }
            } else {
                assert_eq!(mode, 0x40);
                if cmd == 1 {
                    hw.session = u32::from_le_bytes(args[..4].try_into().unwrap());
                } else {
                    assert_eq!(
                        u32::from_le_bytes(args[..4].try_into().unwrap()),
                        hw.session
                    );
                    hw.writes.push((cmd, args.to_vec()));
                    match cmd {
                        0x1901 => {
                            assert_eq!(args[4], 1);
                            let p = args[5] as usize;
                            let idx = args[6] as usize;
                            let method = args[7] as u16;
                            let fid = u16::from_le_bytes(args[8..10].try_into().unwrap());
                            hw.profiles[p].buttons[idx][2] = method;
                            hw.profiles[p].buttons[idx][3] = fid;
                        }
                        0x2a04 => {
                            let p = args[4] as usize;
                            let count = args[5] as usize;
                            hw.profiles[p].dpi = (0..count)
                                .map(|i| {
                                    u16::from_le_bytes(args[6 + 2 * i..8 + 2 * i].try_into().unwrap())
                                })
                                .collect();
                        }
                        0x2a03 => assert_eq!(args[5], 0),
                        0x2801 => hw.active = args[4],
                        _ => panic!("unexpected write {cmd:#x}"),
                    }
                    if hw.fail_command == Some(cmd) && hw.failure_count > 0 {
                        hw.failure_count -= 1;
                        return Err(ElecomError::Transport("適用後に応答が失われました".into()));
                    }
                }
            }
            let csum = checksum(&out[..51]);
            out[51..53].copy_from_slice(&csum.to_le_bytes());
            let mut reply = frame[..11].to_vec();
            reply.extend_from_slice(&out);
            hw.reply = Some(reply);
            Ok(())
        }
    }

    fn fast_timing() -> TimingConfig {
        TimingConfig {
            lock_timeout: Duration::from_millis(30),
            poll_interval: Duration::ZERO,
            retry_delay: Duration::from_millis(3),
        }
    }

    #[test]
    fn checksum_vector_and_read_state() {
        let mut inner = vec![0u8; 51];
        inner[0..5].copy_from_slice(&[0x00, 0x80, 0x00, 0x01, 0x00]);
        assert_eq!(checksum(&inner), 0x2e26);

        let hw = Rc::new(RefCell::new(HardwareState::new()));
        hw.borrow_mut().active = 2;
        hw.borrow_mut().profiles[2].dpi = vec![900];
        {
            let mut ctrl = Controller::open_with(
                &token(),
                |_| Ok(MockHardware(Rc::clone(&hw))),
                fast_timing(),
            )
            .unwrap();
            let state = ctrl.read_state(None).unwrap();
            assert_eq!((state.profile, state.dpi), (3, 900));
            assert_eq!(state.device, token());
            assert!(!state.available_actions.contains(&"cycle_profile".to_string()));
            assert!(state.available_dpi.contains(&950));
            assert!(!state.available_dpi.contains(&1050));
        }
        assert_eq!(hw.borrow().session, 0);
        assert!(hw.borrow().closed);
        assert!(hw.borrow().writes.is_empty());
    }

    #[test]
    fn apply_backup_rollback_and_guards() {
        let tmp = std::env::temp_dir().join(format!("elecom-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        std::env::set_var("XDG_STATE_HOME", &tmp);

        let hw = Rc::new(RefCell::new(HardwareState::new()));
        {
            let mut ctrl = Controller::open_with(
                &token(),
                |_| Ok(MockHardware(Rc::clone(&hw))),
                fast_timing(),
            )
            .unwrap();
            let state = ctrl.read_state(Some(3)).unwrap();
            let mut keys = state.buttons.clone();
            keys[3] = "copy".into();
            let result = ctrl.apply(3, 600, &keys, Some(&state)).unwrap();
            assert_eq!(result.dpi, 600);
            assert!(result.backup_path.is_some());
        }
        assert_eq!(hw.borrow().profiles[2].buttons[3], [3, 4, 1, 20]);

        // Left click cannot be removed completely
        {
            let mut ctrl = Controller::open_with(
                &token(),
                |_| Ok(MockHardware(Rc::clone(&hw))),
                fast_timing(),
            )
            .unwrap();
            let state = ctrl.read_state(Some(1)).unwrap();
            let mut keys = state.buttons.clone();
            keys[0] = "disabled".into();
            assert!(ctrl.apply(1, 500, &keys, None).is_err());

            // Moving left click writes new left click BEFORE removing old left
            keys[3] = "left".into();
            ctrl.apply(1, 500, &keys, None).unwrap();
        }
        let writes: Vec<u8> = hw
            .borrow()
            .writes
            .iter()
            .filter(|(c, _)| *c == 0x1901)
            .map(|(_, a)| a[6])
            .collect();
        assert_eq!(writes.ends_with(&[3, 0]), true);

        // Rollback failure keeps new left click
        let hw2 = Rc::new(RefCell::new(HardwareState::new()));
        {
            let mut ctrl = Controller::open_with(
                &token(),
                |_| Ok(MockHardware(Rc::clone(&hw2))),
                fast_timing(),
            )
            .unwrap();
            let state = ctrl.read_state(Some(1)).unwrap();
            let mut keys = state.buttons.clone();
            keys[0] = "disabled".into();
            keys[3] = "left".into();
            ctrl.fail_write_pair_calls = Some((3, "古い左クリックを復元できません".into()));
            // Trigger error after second write by failing DPI write
            hw2.borrow_mut().fail_command = Some(0x2a04);
            hw2.borrow_mut().failure_count = 1;
            let err = ctrl.apply(1, 600, &keys, None).unwrap_err();
            assert!(err.to_string().contains("復元にも失敗"));
        }
        assert_eq!(hw2.borrow().profiles[0].buttons[3][2..], [3, 1]);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn cli_buttons_and_token_validation() {
        let old: Vec<String> = vec![
            "default".into(),
            "default".into(),
            "default".into(),
            "back".into(),
            "raw:9:30000".into(),
        ];
        let parsed = parse_buttons(&["4=copy".into()], &old).unwrap();
        assert_eq!(parsed[3], "copy");
        assert_eq!(parsed[4], "raw:9:30000");
        for bad in ["0=copy", "6=copy", "x=copy", "4=unrecognized"] {
            assert!(parse_buttons(&[bad.into()], &old).is_err());
        }
        assert!(parse_buttons(&["4=copy".into(), "4=paste".into()], &old).is_err());

        for bad_tok in ["/dev/input/event0", "/dev/hidraw1@bad", "/tmp/hidraw1"] {
            let res = Controller::open_with(
                bad_tok,
                |_| -> Result<MockHardware, ElecomError> { panic!("should not open") },
                fast_timing(),
            );
            assert!(res.is_err());
        }
    }
}
