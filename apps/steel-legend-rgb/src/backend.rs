use std::collections::BTreeSet;
use std::ffi::CString;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use regex::Regex;
use serde::Serialize;

pub const BOARD_VENDOR: &str = "ASRock";
pub const BOARD_NAME: &str = "B550M Steel Legend";

pub const HID_ID: &str = "0003:000026CE:000001A2";
pub const DESCRIPTOR_BYTES: &[u8] = &[
    0x05, 0x01, 0x09, 0x00, 0xa1, 0x01, 0x15, 0x00, 0x25, 0xff, 0x19, 0x00, 0x29, 0xff, 0x95,
    0x40, 0x75, 0x08, 0x81, 0x02, 0x19, 0x00, 0x29, 0xff, 0x91, 0x02, 0xc0,
];

const HIDIOCGRAWINFO: libc::c_ulong = 0x8008_4803;
const HIDIOCGRDESCSIZE: libc::c_ulong = 0x8004_4801;
const HIDIOCGRDESC: libc::c_ulong = 0x9004_4802;

pub const OP_ZONE_SET: u8 = 0x10;
pub const OP_ZONE_READ: u8 = 0x11;
pub const OP_SAVE: u8 = 0x12;
pub const OP_HEADER_READ: u8 = 0x14;

pub const REPORT_ID: u8 = 0x00;
pub const TX_LEN: usize = 65;
pub const RX_LEN: usize = 64;
pub const RX_TIMEOUT_MS: u64 = 1000;

#[derive(Debug, Clone)]
pub struct RGBError(pub String);

impl std::fmt::Display for RGBError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RGBError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZoneState {
    pub index: u8,
    pub name: &'static str,
    pub led_count: u8,
    pub rg_swap: bool,
    pub mode: u8,
    pub color: (u8, u8, u8),
    pub speed: u8,
    pub sync: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceState {
    pub path: String,
    pub zones: Vec<ZoneState>,
    pub counts: [u8; 8],
    pub mask: u8,
    pub swap_mask: u8,
}

#[derive(Clone, Copy)]
pub struct ModeDef {
    pub key: &'static str,
    pub id: u8,
    pub label: &'static str,
}

pub const MODES: &[ModeDef] = &[
    ModeDef { key: "off", id: 0, label: "消灯" },
    ModeDef { key: "static", id: 1, label: "固定色" },
    ModeDef { key: "breathing", id: 2, label: "呼吸" },
    ModeDef { key: "strobe", id: 3, label: "点滅" },
    ModeDef { key: "cycle", id: 4, label: "カラーサイクル" },
    ModeDef { key: "random", id: 5, label: "ランダム" },
    ModeDef { key: "wave", id: 7, label: "ウェーブ" },
    ModeDef { key: "spring", id: 8, label: "スプリング" },
    ModeDef { key: "stack", id: 9, label: "スタック" },
    ModeDef { key: "cram", id: 10, label: "クラム" },
    ModeDef { key: "scan", id: 11, label: "スキャン" },
    ModeDef { key: "neon", id: 12, label: "ネオン" },
    ModeDef { key: "water", id: 13, label: "ウォーター" },
    ModeDef { key: "rainbow", id: 14, label: "レインボー" },
];

pub const COLOR_MODES: &[&str] = &["static", "breathing", "strobe"];

pub const ZONE_NAMES: [&str; 8] = [
    "RGB LED 1 (12V)",
    "RGB LED 2 (12V)",
    "ARGB 1 (5V)",
    "ARGB 2 (5V)",
    "基板 (PCB)",
    "I/Oカバー",
    "チップセット (PCH)",
    "オーディオ",
];

pub fn mode_id(mode: &str) -> Result<u8, RGBError> {
    MODES
        .iter()
        .find(|m| m.key == mode)
        .map(|m| m.id)
        .ok_or_else(|| RGBError(format!("未対応のモードです: {mode}")))
}

pub fn mode_key_from_id(id: u8) -> Option<&'static str> {
    MODES.iter().find(|m| m.id == id).map(|m| m.key)
}

pub fn mode_label_from_id(id: u8) -> &'static str {
    MODES
        .iter()
        .find(|m| m.id == id)
        .map(|m| m.label)
        .unwrap_or("unknown")
}

pub fn mode_label_from_key(key: &str) -> Option<&'static str> {
    MODES.iter().find(|m| m.key == key).map(|m| m.label)
}

pub fn parse_color(value: &str) -> Result<(u8, u8, u8), RGBError> {
    let re = Regex::new(r"^#?([0-9a-fA-F]{6})$").unwrap();
    let trimmed = value.trim();
    let caps = re
        .captures(trimmed)
        .ok_or_else(|| RGBError("不正な色指定です".into()))?;
    let h = &caps[1];
    let r = u8::from_str_radix(&h[0..2], 16).map_err(|_| RGBError("不正な色指定です".into()))?;
    let g = u8::from_str_radix(&h[2..4], 16).map_err(|_| RGBError("不正な色指定です".into()))?;
    let b = u8::from_str_radix(&h[4..6], 16).map_err(|_| RGBError("不正な色指定です".into()))?;
    Ok((r, g, b))
}

pub fn color_hex(color: (u8, u8, u8)) -> String {
    format!("{:02X}{:02X}{:02X}", color.0, color.1, color.2)
}

pub fn speed_to_raw(value: i32) -> Result<u8, RGBError> {
    if !(0..=100).contains(&value) {
        return Err(RGBError("不正な速度指定です".into()));
    }
    Ok(((255.0 * (100 - value) as f64) / 100.0).round() as u8)
}

pub fn speed_percent(raw: u8) -> u8 {
    ((100.0 * (255 - raw as i32) as f64) / 255.0).round() as u8
}

fn scale_color(color: (u8, u8, u8), brightness: i32) -> Result<(u8, u8, u8), RGBError> {
    if !(0..=100).contains(&brightness) {
        return Err(RGBError("不正な輝度指定です".into()));
    }
    if brightness == 100 {
        return Ok(color);
    }
    let f = brightness as f64 / 100.0;
    Ok((
        (color.0 as f64 * f).round() as u8,
        (color.1 as f64 * f).round() as u8,
        (color.2 as f64 * f).round() as u8,
    ))
}

fn read_dmi(path: &str) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

pub fn check_board() -> Result<(), RGBError> {
    let vendor = read_dmi("/sys/class/dmi/id/board_vendor");
    let name = read_dmi("/sys/class/dmi/id/board_name");
    if vendor.as_deref() != Some(BOARD_VENDOR) || name.as_deref() != Some(BOARD_NAME) {
        return Err(RGBError(format!(
            "非対応の基板です (vendor={} name={})",
            vendor.as_deref().unwrap_or("None"),
            name.as_deref().unwrap_or("None")
        )));
    }
    Ok(())
}

fn read_uevent_hid(dev_dir: &Path) -> Option<String> {
    let text = fs::read_to_string(dev_dir.join("device").join("uevent")).ok()?;
    text.lines()
        .find_map(|line| line.strip_prefix("HID_ID="))
        .map(|s| s.trim().to_string())
}

fn read_descriptor(dev_dir: &Path) -> Option<Vec<u8>> {
    fs::read(dev_dir.join("device").join("report_descriptor")).ok()
}

pub fn discover_hidraw() -> Result<String, RGBError> {
    let mut matches = Vec::new();
    if let Ok(entries) = fs::read_dir("/sys/class/hidraw") {
        for entry in entries.flatten() {
            let dev_dir = entry.path();
            if read_uevent_hid(&dev_dir).as_deref() != Some(HID_ID) {
                continue;
            }
            if read_descriptor(&dev_dir).as_deref() != Some(DESCRIPTOR_BYTES) {
                continue;
            }
            if let Some(base) = dev_dir.file_name().and_then(|s| s.to_str()) {
                matches.push(format!("/dev/{base}"));
            }
        }
    }
    matches.sort();
    if matches.is_empty() {
        return Err(RGBError(
            "対応するRGBコントローラが見つかりません。udevルールを確認してください。".into(),
        ));
    }
    if matches.len() > 1 {
        return Err(RGBError(format!(
            "対応するRGBコントローラが複数見つかりました: {}",
            matches.join(", ")
        )));
    }
    Ok(matches.remove(0))
}

pub trait Transport {
    fn path(&self) -> &str;
    fn exchange(&mut self, packet: &[u8]) -> Result<Vec<u8>, RGBError>;
    fn close(&mut self);
}

pub struct HidTransport {
    path: String,
    fd: Option<libc::c_int>,
}

impl HidTransport {
    pub fn new(path: &str) -> Self {
        Self {
            path: path.to_string(),
            fd: None,
        }
    }

    pub fn open(&mut self) -> Result<(), RGBError> {
        let c_path = CString::new(self.path.as_str())
            .map_err(|_| RGBError("デバイスパスが不正です".into()))?;
        let fd = unsafe {
            libc::open(
                c_path.as_ptr(),
                libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            if matches!(err.raw_os_error(), Some(libc::EACCES) | Some(libc::EPERM)) {
                return Err(RGBError(
                    "権限がありません。このアプリの限定udevルールを反映し再接続してください。"
                        .into(),
                ));
            }
            return Err(RGBError(format!("デバイスをオープンできません: {err}")));
        }
        if unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let err = std::io::Error::last_os_error();
            unsafe {
                libc::close(fd);
            }
            if matches!(err.raw_os_error(), Some(libc::EACCES) | Some(libc::EAGAIN)) {
                return Err(RGBError(
                    "デバイスが他のプロセスによってロックされています".into(),
                ));
            }
            return Err(RGBError(format!("ロックに失敗しました: {err}")));
        }
        self.fd = Some(fd);
        if let Err(e) = self.validate_fd(fd) {
            self.close();
            return Err(e);
        }
        Ok(())
    }

    fn validate_fd(&self, fd: libc::c_int) -> Result<(), RGBError> {
        let mut raw_info = [0u8; 8];
        if unsafe { libc::ioctl(fd, HIDIOCGRAWINFO, raw_info.as_mut_ptr()) } < 0 {
            let err = std::io::Error::last_os_error();
            return Err(RGBError(format!("デバイス情報の取得に失敗しました: {err}")));
        }
        let bus = u32::from_ne_bytes(raw_info[0..4].try_into().unwrap());
        let vid = u16::from_ne_bytes(raw_info[4..6].try_into().unwrap());
        let pid = u16::from_ne_bytes(raw_info[6..8].try_into().unwrap());
        if bus != 3 || vid != 0x26CE || pid != 0x01A2 {
            return Err(RGBError(format!(
                "デバイスIDが一致しません (bus={bus} vid={vid:04x} pid={pid:04x})"
            )));
        }

        let mut size_buf = [0u8; 4];
        if unsafe { libc::ioctl(fd, HIDIOCGRDESCSIZE, size_buf.as_mut_ptr()) } < 0 {
            let err = std::io::Error::last_os_error();
            return Err(RGBError(format!(
                "レポート記述子の取得に失敗しました: {err}"
            )));
        }
        let size = u32::from_ne_bytes(size_buf) as usize;
        if !(1..=4096).contains(&size) {
            return Err(RGBError("レポート記述子のサイズが不正です".into()));
        }

        let mut desc_buf = vec![0u8; 4100];
        desc_buf[0..4].copy_from_slice(&(size as u32).to_ne_bytes());
        if unsafe { libc::ioctl(fd, HIDIOCGRDESC, desc_buf.as_mut_ptr()) } < 0 {
            let err = std::io::Error::last_os_error();
            return Err(RGBError(format!(
                "レポート記述子の取得に失敗しました: {err}"
            )));
        }
        let dsize = u32::from_ne_bytes(desc_buf[0..4].try_into().unwrap()) as usize;
        if dsize != size {
            return Err(RGBError("レポート記述子のサイズが一致しません".into()));
        }
        if &desc_buf[4..4 + size] != DESCRIPTOR_BYTES {
            return Err(RGBError("レポート記述子が一致しません".into()));
        }
        Ok(())
    }

    fn write_all(&self, fd: libc::c_int, packet: &[u8]) -> Result<(), RGBError> {
        if packet.len() != TX_LEN {
            return Err(RGBError("送信パケット長が不正です".into()));
        }
        let deadline = Instant::now() + Duration::from_millis(RX_TIMEOUT_MS);
        loop {
            let n = unsafe {
                libc::write(fd, packet.as_ptr() as *const libc::c_void, packet.len())
            };
            if n == TX_LEN as isize {
                return Ok(());
            }
            if n >= 0 {
                return Err(RGBError("書き込みが不完全です".into()));
            }
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                if Instant::now() > deadline {
                    return Err(RGBError("書き込みタイムアウト".into()));
                }
                continue;
            }
            return Err(RGBError(format!("書き込みに失敗しました: {err}")));
        }
    }

    fn read_exact(&self, fd: libc::c_int) -> Result<Vec<u8>, RGBError> {
        let deadline = Instant::now() + Duration::from_millis(RX_TIMEOUT_MS);
        loop {
            let now = Instant::now();
            if now >= deadline {
                return Err(RGBError("読み取りタイムアウト".into()));
            }
            let remaining = (deadline - now).as_millis().max(1) as libc::c_int;
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let prc = unsafe { libc::poll(&mut pfd, 1, remaining) };
            if prc < 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return Err(RGBError(format!("読み取りに失敗しました: {err}")));
            }
            if prc == 0 {
                continue;
            }
            let mut buf = vec![0u8; RX_LEN];
            let n = unsafe { libc::read(fd, buf.as_mut_ptr() as *mut libc::c_void, RX_LEN) };
            if n < 0 {
                let err = std::io::Error::last_os_error();
                if matches!(err.raw_os_error(), Some(libc::EAGAIN) | Some(libc::EINTR)) {
                    continue;
                }
                return Err(RGBError(format!("読み取りに失敗しました: {err}")));
            }
            if n as usize != RX_LEN {
                return Err(RGBError("読み取り長が不正です".into()));
            }
            return Ok(buf);
        }
    }
}

impl Drop for HidTransport {
    fn drop(&mut self) {
        self.close();
    }
}

impl Transport for HidTransport {
    fn path(&self) -> &str {
        &self.path
    }

    fn exchange(&mut self, packet: &[u8]) -> Result<Vec<u8>, RGBError> {
        let Some(fd) = self.fd else {
            return Err(RGBError("デバイスがオープンされていません".into()));
        };
        self.write_all(fd, packet)?;
        self.read_exact(fd)
    }

    fn close(&mut self) {
        if let Some(fd) = self.fd.take() {
            unsafe {
                libc::flock(fd, libc::LOCK_UN);
                libc::close(fd);
            }
        }
    }
}

fn build_header_read(index: u8) -> [u8; TX_LEN] {
    let mut pkt = [0u8; TX_LEN];
    pkt[0] = REPORT_ID;
    pkt[1] = OP_HEADER_READ;
    pkt[3] = index;
    pkt
}

fn build_zone_read(zone: u8) -> [u8; TX_LEN] {
    let mut pkt = [0u8; TX_LEN];
    pkt[0] = REPORT_ID;
    pkt[1] = OP_ZONE_READ;
    pkt[3] = zone;
    pkt
}

fn build_zone_set(
    zone: u8,
    mode_id: u8,
    color: (u8, u8, u8),
    raw_speed: u8,
    swap: bool,
) -> [u8; TX_LEN] {
    let mut pkt = [0u8; TX_LEN];
    pkt[0] = REPORT_ID;
    pkt[1] = OP_ZONE_SET;
    pkt[3] = zone;
    pkt[4] = mode_id;
    let (r, g, b) = color;
    if swap {
        pkt[5] = r;
        pkt[6] = g;
        pkt[7] = b;
    } else {
        pkt[5] = g;
        pkt[6] = r;
        pkt[7] = b;
    }
    pkt[8] = raw_speed;
    pkt[9] = 0xFF;
    pkt[10] = 0x00;
    pkt[16] = 0x00;
    pkt
}

fn build_save() -> [u8; TX_LEN] {
    let mut pkt = [0u8; TX_LEN];
    pkt[0] = REPORT_ID;
    pkt[1] = OP_SAVE;
    pkt
}

fn check_reply(reply: &[u8], request_index: u8, expect_index: bool) -> Result<(), RGBError> {
    if reply.len() != RX_LEN {
        return Err(RGBError("応答長が不正です".into()));
    }
    if expect_index && reply[3] != request_index {
        return Err(RGBError(format!(
            "応答インデックスが一致しません (期待={} 実際={})",
            request_index, reply[3]
        )));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy)]
pub enum ZoneTarget {
    All,
    One(u8),
}

pub struct Controller<T: Transport> {
    transport: T,
    owns: bool,
}

impl Controller<HidTransport> {
    pub fn open_default() -> Result<Self, RGBError> {
        check_board()?;
        let path = discover_hidraw()?;
        let mut t = HidTransport::new(&path);
        t.open()?;
        Ok(Self {
            transport: t,
            owns: true,
        })
    }
}

impl<T: Transport> Controller<T> {
    pub fn with_transport(transport: T) -> Self {
        Self {
            transport,
            owns: false,
        }
    }

    pub fn close(&mut self) {
        if self.owns {
            self.transport.close();
        }
    }

    fn read_header(&mut self, index: u8) -> Result<Vec<u8>, RGBError> {
        let reply = self.transport.exchange(&build_header_read(index))?;
        check_reply(&reply, index, true)?;
        Ok(reply)
    }

    pub fn read_state(&mut self) -> Result<DeviceState, RGBError> {
        let mut counts = [0u8; 8];
        let reply = self.read_header(2)?;
        for i in 0..8 {
            counts[i] = reply[4 + i];
            if counts[i] > 100 {
                return Err(RGBError("LEDカウントが不正です".into()));
            }
        }
        let swap_mask = self.read_header(3)?[4];
        let mask = self.read_header(1)?[4];

        let mut present = Vec::new();
        for i in 0..8 {
            if (mask & (1 << i)) != 0 && counts[i] != 0x1E {
                present.push(i as u8);
            }
        }
        if present.is_empty() {
            return Err(RGBError("有効なゾーンが見つかりません".into()));
        }

        let mut zones = Vec::with_capacity(present.len());
        for i in present {
            let reply = self.transport.exchange(&build_zone_read(i))?;
            check_reply(&reply, i, true)?;
            let mode = reply[4];
            let swap = (swap_mask & (1 << i)) != 0;
            let color = if swap {
                (reply[5], reply[6], reply[7])
            } else {
                (reply[6], reply[5], reply[7])
            };
            let speed = reply[8];
            let sync_val = reply[10];
            if sync_val > 1 {
                return Err(RGBError("同期フラグが不正です".into()));
            }
            zones.push(ZoneState {
                index: i,
                name: ZONE_NAMES[i as usize],
                led_count: counts[i as usize],
                rg_swap: swap,
                mode,
                color,
                speed,
                sync: sync_val != 0,
            });
        }

        Ok(DeviceState {
            path: self.transport.path().to_string(),
            zones,
            counts,
            mask,
            swap_mask,
        })
    }

    fn read_zone(&mut self, zone: u8, swap_mask: u8) -> Result<(u8, (u8, u8, u8), u8), RGBError> {
        let reply = self.transport.exchange(&build_zone_read(zone))?;
        check_reply(&reply, zone, true)?;
        let swap = (swap_mask & (1 << zone)) != 0;
        let color = if swap {
            (reply[5], reply[6], reply[7])
        } else {
            (reply[6], reply[5], reply[7])
        };
        Ok((reply[4], color, reply[8]))
    }

    pub fn apply(
        &mut self,
        zone: ZoneTarget,
        mode: &str,
        color: &str,
        speed: i32,
        brightness: i32,
    ) -> Result<DeviceState, RGBError> {
        let mid = mode_id(mode)?;
        let parsed_color = parse_color(color)?;
        let raw_speed = speed_to_raw(speed)?;
        if !(0..=100).contains(&brightness) {
            return Err(RGBError("不正な輝度指定です".into()));
        }
        let scaled = if COLOR_MODES.contains(&mode) {
            scale_color(parsed_color, brightness)?
        } else {
            parsed_color
        };

        if let ZoneTarget::One(z) = zone {
            if z > 7 {
                return Err(RGBError("不正なゾーン指定です".into()));
            }
        }

        let state = self.read_state()?;
        let present: BTreeSet<u8> = state.zones.iter().map(|z| z.index).collect();
        let targets: Vec<u8> = match zone {
            ZoneTarget::All => present.iter().copied().collect(),
            ZoneTarget::One(z) => {
                if !present.contains(&z) {
                    return Err(RGBError(format!("ゾーンが存在しません: {z}")));
                }
                vec![z]
            }
        };

        let mut applied: Vec<u8> = Vec::new();
        for z in targets {
            let swap = (state.swap_mask & (1 << z)) != 0;
            let packet = build_zone_set(z, mid, scaled, raw_speed, swap);
            let res: Result<(), RGBError> = (|| {
                let reply = self.transport.exchange(&packet)?;
                check_reply(&reply, z, false)?;
                let back = self.read_zone(z, state.swap_mask)?;
                if back != (mid, scaled, raw_speed) {
                    let reply2 = self.transport.exchange(&packet)?;
                    check_reply(&reply2, z, false)?;
                    let back2 = self.read_zone(z, state.swap_mask)?;
                    if back2 != (mid, scaled, raw_speed) {
                        return Err(RGBError(format!(
                            "ゾーン {z} の設定が反映されませんでした"
                        )));
                    }
                }
                Ok(())
            })();

            match res {
                Ok(()) => applied.push(z),
                Err(exc) => {
                    let mut msg = format!(
                        "ゾーン {z} の適用に失敗しました（この領域の状態は不確実です）: {exc}"
                    );
                    if !applied.is_empty() {
                        let list: Vec<String> = applied.iter().map(|x| x.to_string()).collect();
                        msg.push_str(&format!(" (適用済み: {})", list.join(", ")));
                    }
                    return Err(RGBError(msg));
                }
            }
        }

        self.read_state().map_err(|exc| {
            let mut msg = format!("状態の読み取りに失敗しました: {exc}");
            if !applied.is_empty() {
                let list: Vec<String> = applied.iter().map(|x| x.to_string()).collect();
                msg.push_str(&format!(" (適用済み: {})", list.join(", ")));
            }
            RGBError(msg)
        })
    }

    pub fn save(&mut self) -> Result<bool, RGBError> {
        self.read_state()?;
        let reply = self.transport.exchange(&build_save())?;
        check_reply(&reply, 0, false)?;
        Ok(true)
    }
}

impl<T: Transport> Drop for Controller<T> {
    fn drop(&mut self) {
        self.close();
    }
}

#[derive(Serialize)]
pub struct ZoneJson {
    pub index: u8,
    pub name: &'static str,
    pub led_count: u8,
    pub rg_swap: bool,
    pub mode: u8,
    pub color: String,
    pub speed_raw: u8,
    pub speed_percent: u8,
    pub sync: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode_label: Option<&'static str>,
}

#[derive(Serialize)]
pub struct StateJson {
    pub path: String,
    pub zones: Vec<ZoneJson>,
    pub counts: [u8; 8],
    pub mask: u8,
    pub swap_mask: u8,
}

pub fn state_to_json(state: &DeviceState, with_labels: bool) -> StateJson {
    let zones = state
        .zones
        .iter()
        .map(|z| ZoneJson {
            index: z.index,
            name: z.name,
            led_count: z.led_count,
            rg_swap: z.rg_swap,
            mode: z.mode,
            color: color_hex(z.color),
            speed_raw: z.speed,
            speed_percent: speed_percent(z.speed),
            sync: z.sync,
            mode_label: if with_labels {
                Some(mode_label_from_id(z.mode))
            } else {
                None
            },
        })
        .collect();
    StateJson {
        path: state.path.clone(),
        zones,
        counts: state.counts,
        mask: state.mask,
        swap_mask: state.swap_mask,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeBoard {
        packets: Vec<Vec<u8>>,
        sync: bool,
        transition: bool,
        reject: bool,
        fail_zone: Option<u8>,
        last_index: u8,
        mask: u8,
        counts: [u8; 8],
        swap: u8,
        values: [[u8; 5]; 8],
    }

    impl FakeBoard {
        fn new(sync: bool, reject: bool, fail_zone: Option<u8>) -> Self {
            Self {
                packets: Vec::new(),
                sync,
                transition: sync,
                reject,
                fail_zone,
                last_index: 6,
                mask: 0x6f,
                counts: [1, 1, 80, 80, 5, 7, 8, 30],
                swap: 0x1c,
                values: [[0u8; 5]; 8],
            }
        }
    }

    impl Transport for FakeBoard {
        fn path(&self) -> &str {
            "/dev/fake-steel-legend"
        }
        fn close(&mut self) {}
        fn exchange(&mut self, packet: &[u8]) -> Result<Vec<u8>, RGBError> {
            assert_eq!(packet.len(), 65);
            assert_eq!(packet[0], 0);
            self.packets.push(packet.to_vec());
            let cmd = packet[1];
            let index = packet[3];
            let mut reply = vec![0u8; 64];
            reply[0..3].copy_from_slice(&[0x05, 0x01, 0x00]);
            reply[3] = self.last_index;
            match cmd {
                0x14 => {
                    reply[3] = index;
                    match index {
                        1 => reply[4] = self.mask,
                        2 => reply[4..12].copy_from_slice(&self.counts),
                        3 => reply[4] = self.swap,
                        _ => panic!("unexpected header"),
                    }
                    self.last_index = index;
                }
                0x11 => {
                    reply[3] = index;
                    reply[4..9].copy_from_slice(&self.values[index as usize]);
                    reply[9] = 0xff;
                    reply[10] = u8::from(self.sync);
                    self.last_index = index;
                }
                0x10 => {
                    assert!(matches!(index, 0 | 1 | 2 | 3 | 5 | 6));
                    assert_eq!(packet[10], 0);
                    assert_eq!(packet[16], 0);
                    if self.fail_zone == Some(index) {
                        return Err(RGBError("test disconnect".into()));
                    }
                    if self.transition {
                        self.transition = false;
                    } else if !self.reject {
                        self.values[index as usize].copy_from_slice(&packet[4..9]);
                        self.sync = false;
                    }
                }
                0x12 => {}
                _ => panic!("forbidden opcode {cmd:#x}"),
            }
            Ok(reply)
        }
    }

    #[test]
    fn startup_and_golden_packet_tests() {
        let mut ctrl = Controller::with_transport(FakeBoard::new(true, false, None));
        let state = ctrl.read_state().unwrap();
        let indices: Vec<u8> = state.zones.iter().map(|z| z.index).collect();
        assert_eq!(indices, [0, 1, 2, 3, 5, 6]);
        assert!(state.zones.last().unwrap().name.contains("PCH"));

        let state2 = ctrl
            .apply(ZoneTarget::One(5), "static", "181008", 20, 100)
            .unwrap();
        let writes: Vec<&Vec<u8>> = ctrl
            .transport
            .packets
            .iter()
            .filter(|p| p[1] == 0x10)
            .collect();
        assert_eq!(writes.len(), 2);
        let mut expected = vec![0u8; 65];
        expected[..10].copy_from_slice(&[0x00, 0x10, 0x00, 0x05, 0x01, 0x10, 0x18, 0x08, 0xcc, 0xff]);
        assert_eq!(writes[0], &expected);
        let z5 = state2.zones.iter().find(|z| z.index == 5).unwrap();
        assert_eq!(z5.color, (24, 16, 8));
        assert_eq!(z5.speed, 204);
        assert_eq!(z5.mode, 1);
        assert!(!z5.sync);
    }

    #[test]
    fn rgb_mask_brightness_and_retry_stop() {
        let mut ctrl = Controller::with_transport(FakeBoard::new(false, false, None));
        let st = ctrl
            .apply(ZoneTarget::One(2), "breathing", "804020", 0, 50)
            .unwrap();
        let write = ctrl
            .transport
            .packets
            .iter()
            .find(|p| p[1] == 0x10)
            .unwrap();
        assert_eq!(&write[3..10], &[0x02, 0x02, 0x40, 0x20, 0x10, 0xff, 0xff]);
        assert_eq!(
            st.zones.iter().find(|z| z.index == 2).unwrap().color,
            (64, 32, 16)
        );

        let mut rej = Controller::with_transport(FakeBoard::new(false, true, None));
        assert!(rej
            .apply(ZoneTarget::All, "static", "123456", 50, 100)
            .is_err());
        let rej_zones: Vec<u8> = rej
            .transport
            .packets
            .iter()
            .filter(|p| p[1] == 0x10)
            .map(|p| p[3])
            .collect();
        assert_eq!(rej_zones, [0, 0]);

        let mut fail = Controller::with_transport(FakeBoard::new(false, false, Some(1)));
        let err = fail
            .apply(ZoneTarget::All, "static", "123456", 50, 100)
            .unwrap_err();
        assert!(err.to_string().contains('0') && err.to_string().contains('1'));
    }

    #[test]
    fn validation_and_save_tests() {
        let mut ctrl = Controller::with_transport(FakeBoard::new(false, false, None));
        assert!(ctrl
            .apply(ZoneTarget::One(8), "static", "123456", 50, 100)
            .is_err());
        assert!(ctrl
            .apply(ZoneTarget::One(5), "music", "123456", 50, 100)
            .is_err());
        assert!(ctrl
            .apply(ZoneTarget::One(5), "static", "xyz", 50, 100)
            .is_err());
        assert!(ctrl
            .apply(ZoneTarget::One(5), "static", "123456", -1, 100)
            .is_err());
        assert!(ctrl
            .apply(ZoneTarget::One(5), "static", "123456", 50, 101)
            .is_err());
        assert!(ctrl.transport.packets.is_empty());

        assert!(ctrl
            .apply(ZoneTarget::One(4), "static", "123456", 50, 100)
            .is_err());
        assert!(ctrl.save().unwrap());
        assert_eq!(ctrl.transport.packets.last().unwrap()[1], 0x12);
        assert_eq!(
            [speed_to_raw(0).unwrap(), speed_to_raw(50).unwrap(), speed_to_raw(100).unwrap()],
            [255, 128, 0]
        );
        assert_eq!(
            [speed_percent(255), speed_percent(128), speed_percent(0)],
            [0, 50, 100]
        );
    }
}
