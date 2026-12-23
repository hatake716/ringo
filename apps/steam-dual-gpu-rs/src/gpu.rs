//! Sysfs Radeon discovery, `win11-gpu.lock` shared lease, PCI validation,
//! and Lossless Scaling dual-GPU environment resolution.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::ErrorKind;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};

pub const ASUS_SUBSYSTEM: (&str, &str) = ("0x1043", "0x060d");
pub const ASROCK_SUBSYSTEM: (&str, &str) = ("0x1849", "0x5324");
pub const DEFAULT_SYSFS_ROOT: &str = "/sys";
pub const DEFAULT_GPU_LOCK_PATH: &str = "/run/lock/win11-gpu.lock";

const LOCK_SH: i32 = 1;
const LOCK_NB: i32 = 4;
const EINTR_ERRNO: i32 = 4;

extern "C" {
    fn flock(fd: i32, operation: i32) -> i32;
}

#[derive(Debug)]
pub struct GpuLease {
    pub file: Option<File>,
    pub vm_switching: bool,
}

impl GpuLease {
    pub fn acquire(lock_path: &Path) -> Self {
        let file = match File::open(lock_path) {
            Ok(f) => f,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                return Self {
                    file: None,
                    vm_switching: false,
                };
            }
            Err(_) => {
                return Self {
                    file: None,
                    vm_switching: true,
                };
            }
        };

        loop {
            let rc = unsafe { flock(file.as_raw_fd(), LOCK_SH | LOCK_NB) };
            if rc == 0 {
                return Self {
                    file: Some(file),
                    vm_switching: false,
                };
            }
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(EINTR_ERRNO) {
                continue;
            }
            drop(file);
            return Self {
                file: None,
                vm_switching: true,
            };
        }
    }

    pub fn has_lease(&self) -> bool {
        self.file.is_some()
    }

    pub fn release(&mut self) {
        self.file = None;
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RenderScan {
    pub asus: Option<String>,
    pub asrock: Option<String>,
    pub display_pci: Option<String>,
    pub render_node_count: usize,
}

fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

pub fn normalize_pci(pci: &str) -> String {
    pci.to_ascii_lowercase()
}

pub fn detect_display_pci(sysfs_root: &Path) -> Option<String> {
    let drm_dir = sysfs_root.join("class/drm");
    let Ok(entries) = fs::read_dir(&drm_dir) else {
        return None;
    };

    let mut connectors: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .filter(|e| {
            let name = e.file_name();
            let s = name.to_string_lossy();
            s.starts_with("card") && s.contains('-')
        })
        .map(|e| e.path())
        .collect();
    connectors.sort();

    for conn in connectors {
        if read_trimmed(&conn.join("status")).as_deref() != Some("connected") {
            continue;
        }
        let Some(name) = conn.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        let Some((card_name, _)) = name.split_once('-') else {
            continue;
        };
        let dev_link = drm_dir.join(card_name).join("device");
        let resolved = fs::canonicalize(&dev_link)
            .or_else(|_| fs::canonicalize(conn.join("device")))
            .ok();
        if let Some(path) = resolved {
            if let Some(bdf) = path.file_name().map(|n| normalize_pci(&n.to_string_lossy())) {
                if validate_pci(&bdf, "Display GPU").is_ok() {
                    return Some(bdf);
                }
            }
        }
    }
    None
}

fn parse_gt_s(speed: &str) -> f64 {
    speed
        .split_whitespace()
        .next()
        .and_then(|num| num.parse::<f64>().ok())
        .unwrap_or(0.0)
}

fn looks_like_pci_bdf(name: &str) -> bool {
    let b = name.as_bytes();
    b.len() == 12 && b[4] == b':' && b[7] == b':' && b[10] == b'.'
}

fn query_effective_pcie_link(sysfs_root: &Path, pci: &str) -> Option<(f64, String, String)> {
    let dev = sysfs_root.join("bus/pci/devices").join(pci);
    let consider = |dir: &Path, best: &mut Option<(f64, String, String)>| {
        let Some(speed) = read_trimmed(&dir.join("current_link_speed")) else {
            return;
        };
        let Some(width) = read_trimmed(&dir.join("current_link_width")) else {
            return;
        };
        let Ok(w_num) = width.parse::<f64>() else {
            return;
        };
        let s_num = parse_gt_s(&speed);
        if s_num <= 0.0 || w_num <= 0.0 {
            return;
        }
        let bw = s_num * w_num;
        if best.as_ref().is_none_or(|(cur_bw, _, _)| bw < *cur_bw) {
            *best = Some((bw, speed, width));
        }
    };

    let mut best: Option<(f64, String, String)> = None;
    if let Ok(canon) = fs::canonicalize(&dev) {
        let mut cur: Option<&Path> = Some(canon.as_path());
        while let Some(dir) = cur {
            if let Some(name) = dir.file_name().and_then(|n| n.to_str()) {
                if looks_like_pci_bdf(name) {
                    consider(dir, &mut best);
                }
            }
            cur = dir.parent();
        }
    }
    if best.is_none() {
        consider(&dev, &mut best);
    }
    best
}

pub fn read_pcie_link_info(sysfs_root: &Path, pci: &str) -> Option<(String, String)> {
    query_effective_pcie_link(sysfs_root, pci).map(|(_, speed, width)| (speed, width))
}

pub fn read_pcie_bandwidth_score(sysfs_root: &Path, pci: &str) -> Option<f64> {
    query_effective_pcie_link(sysfs_root, pci).map(|(bw, _, _)| bw)
}

pub fn read_power_profile(sysfs_root: &Path, pci: &str) -> Option<String> {
    let text = fs::read_to_string(
        sysfs_root
            .join("bus/pci/devices")
            .join(pci)
            .join("pp_power_profile_mode"),
    )
    .ok()?;
    for line in text.lines() {
        if line.contains('*') {
            return Some(line.trim().to_string());
        }
    }
    None
}

pub fn scan_render_nodes(sysfs_root: &Path) -> RenderScan {
    let drm_dir = sysfs_root.join("class/drm");
    let Ok(entries) = fs::read_dir(&drm_dir) else {
        return RenderScan::default();
    };

    let mut nodes: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with("renderD"))
        .map(|e| e.path())
        .collect();
    nodes.sort();

    let mut scan = RenderScan {
        asus: None,
        asrock: None,
        display_pci: detect_display_pci(sysfs_root),
        render_node_count: nodes.len(),
    };

    for node in nodes {
        let dev = node.join("device");
        let Some(vendor) = read_trimmed(&dev.join("subsystem_vendor")) else {
            continue;
        };
        let Some(device) = read_trimmed(&dev.join("subsystem_device")) else {
            continue;
        };
        let Ok(resolved) = fs::canonicalize(&dev) else {
            continue;
        };
        let Some(bdf) = resolved
            .file_name()
            .map(|n| normalize_pci(&n.to_string_lossy()))
        else {
            continue;
        };

        if vendor.eq_ignore_ascii_case(ASUS_SUBSYSTEM.0)
            && device.eq_ignore_ascii_case(ASUS_SUBSYSTEM.1)
        {
            scan.asus = Some(bdf);
        } else if vendor.eq_ignore_ascii_case(ASROCK_SUBSYSTEM.0)
            && device.eq_ignore_ascii_case(ASROCK_SUBSYSTEM.1)
        {
            scan.asrock = Some(bdf);
        }
    }

    scan
}

pub fn validate_pci(pci: &str, label: &str) -> Result<(), String> {
    let b = pci.as_bytes();
    let valid_format = b.len() == 12
        && b[4] == b':'
        && b[7] == b':'
        && b[10] == b'.'
        && is_lower_hex_slice(&b[0..4])
        && is_lower_hex_slice(&b[5..7])
        && is_lower_hex_slice(&b[8..10])
        && matches!(b[11], b'0'..=b'7');

    if !valid_format {
        return Err(format!("エラー: {label} の PCI 形式が不正: {pci}"));
    }

    Ok(())
}

fn is_lower_hex_slice(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .all(|&b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn gpu_ready(sysfs_root: &Path, pci: &str) -> bool {
    let dev = sysfs_root.join("bus/pci/devices").join(pci);
    // Use `read_link` rather than `canonicalize` so synthetic mounts whose
    // `/sys/drivers/amdgpu` target does not exist still check driver binding.
    let Ok(driver_target) = fs::read_link(dev.join("driver")) else {
        return false;
    };
    if driver_target.file_name() != Some(OsStr::new("amdgpu")) {
        return false;
    }

    let Ok(entries) = fs::read_dir(dev.join("drm")) else {
        return false;
    };
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().starts_with("renderD") && entry.path().exists() {
            return true;
        }
    }
    false
}

pub fn validate_gpu_class(sysfs_root: &Path, pci: &str, label: &str) -> Result<(), String> {
    let class_file = sysfs_root.join("bus/pci/devices").join(pci).join("class");
    let Ok(class_text) = fs::read_to_string(&class_file) else {
        return Err(format!(
            "エラー: {label} が見つかりません: /sys/bus/pci/devices/{pci}"
        ));
    };
    let class_trimmed = class_text.trim();
    let base_class = class_trimmed.get(2..4).unwrap_or("");
    if !base_class.eq_ignore_ascii_case("03") {
        return Err(format!(
            "エラー: {label} ({pci}) はディスプレイコントローラ (class 0x03) ではありません: class={class_trimmed}"
        ));
    }
    Ok(())
}

pub fn pci_to_lsfg(pci: &str) -> String {
    pci.to_string()
}

pub fn pci_to_dri_prime(pci: &str) -> String {
    let mut out = String::with_capacity(4 + pci.len());
    out.push_str("pci-");
    for ch in pci.chars() {
        match ch {
            ':' | '.' => out.push('_'),
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct FakeSysfs {
        root: PathBuf,
        sysfs: PathBuf,
        lock: PathBuf,
    }

    impl FakeSysfs {
        fn new(name: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let root = std::env::temp_dir().join(format!(
                "steam-dual-gpu-sysfs-{name}-{}-{nanos}",
                std::process::id()
            ));
            let sysfs = root.join("sys");
            let lock = root.join("win11-gpu.lock");
            fs::create_dir_all(&sysfs).unwrap();
            Self { root, sysfs, lock }
        }

        fn add_radeon(&self, bdf: &str, vendor: &str, device: &str, render_idx: u32, driver: &str) {
            let dev = self.sysfs.join("bus/pci/devices").join(bdf);
            fs::create_dir_all(&dev).unwrap();
            fs::write(dev.join("class"), "0x030000\n").unwrap();
            fs::write(dev.join("subsystem_vendor"), format!("{vendor}\n")).unwrap();
            fs::write(dev.join("subsystem_device"), format!("{device}\n")).unwrap();
            symlink(format!("/sys/drivers/{driver}"), dev.join("driver")).unwrap();

            if driver == "amdgpu" {
                let render = format!("renderD{render_idx}");
                let node = self.sysfs.join("class/drm").join(&render);
                fs::create_dir_all(&node).unwrap();
                symlink(&dev, node.join("device")).unwrap();
                let drm_dir = dev.join("drm");
                fs::create_dir_all(&drm_dir).unwrap();
                fs::write(drm_dir.join(&render), b"").unwrap();
            }
        }

        fn add_connected_display(&self, bdf: &str, card_idx: u32, connector: &str) {
            let dev = self.sysfs.join("bus/pci/devices").join(bdf);
            let card = self.sysfs.join("class/drm").join(format!("card{card_idx}"));
            fs::create_dir_all(&card).unwrap();
            symlink(&dev, card.join("device")).unwrap();
            let conn = self
                .sysfs
                .join("class/drm")
                .join(format!("card{card_idx}-{connector}"));
            fs::create_dir_all(&conn).unwrap();
            fs::write(conn.join("status"), "connected\n").unwrap();
        }
    }

    impl Drop for FakeSysfs {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn converts_pci_formats() {
        assert_eq!(pci_to_lsfg("0000:0b:00.0"), "0000:0b:00.0");
        assert_eq!(pci_to_lsfg("0000:06:00.0"), "0000:06:00.0");
        assert_eq!(pci_to_lsfg("0000:12:01.0"), "0000:12:01.0");
        assert_eq!(pci_to_dri_prime("0000:0b:00.0"), "pci-0000_0b_00_0");
    }

    #[test]
    fn validates_pci_format_and_domain() {
        assert!(validate_pci("0000:0b:00.0", "描画 GPU").is_ok());
        assert!(validate_pci("0001:0b:00.0", "描画 GPU").is_ok());
        let bad = validate_pci("0000:0b:00.8", "描画 GPU").unwrap_err();
        assert!(bad.contains("PCI 形式が不正"));
    }

    #[test]
    fn scans_radeon_cards_and_validates_class() {
        let f = FakeSysfs::new("scan");
        f.add_radeon("0000:06:00.0", ASUS_SUBSYSTEM.0, ASUS_SUBSYSTEM.1, 128, "amdgpu");
        f.add_radeon("0000:0b:00.0", ASROCK_SUBSYSTEM.0, ASROCK_SUBSYSTEM.1, 129, "amdgpu");
        f.add_connected_display("0000:06:00.0", 1, "DP-2");

        let scan = scan_render_nodes(&f.sysfs);
        assert_eq!(scan.asus.as_deref(), Some("0000:06:00.0"));
        assert_eq!(scan.asrock.as_deref(), Some("0000:0b:00.0"));
        assert_eq!(scan.display_pci.as_deref(), Some("0000:06:00.0"));
        assert_eq!(scan.render_node_count, 2);
        assert!(gpu_ready(&f.sysfs, "0000:06:00.0"));
        assert!(gpu_ready(&f.sysfs, "0000:0b:00.0"));
        assert!(validate_gpu_class(&f.sysfs, "0000:0b:00.0", "描画 GPU").is_ok());

        let nic = f.sysfs.join("bus/pci/devices/0000:08:00.0");
        fs::create_dir_all(&nic).unwrap();
        fs::write(nic.join("class"), "0x020000\n").unwrap();
        let err = validate_gpu_class(&f.sysfs, "0000:08:00.0", "描画 GPU").unwrap_err();
        assert!(err.contains("ディスプレイコントローラ (class 0x03) ではありません"));
    }

    #[test]
    fn detects_vfio_bound_card_as_not_ready() {
        let f = FakeSysfs::new("vfio");
        f.add_radeon("0000:0b:00.0", ASROCK_SUBSYSTEM.0, ASROCK_SUBSYSTEM.1, 129, "vfio-pci");
        assert!(!gpu_ready(&f.sysfs, "0000:0b:00.0"));
    }

    #[test]
    fn gpu_lease_behavior_with_missing_and_exclusive_lock() {
        let f = FakeSysfs::new("lock");
        let missing = GpuLease::acquire(&f.lock);
        assert!(!missing.has_lease());
        assert!(!missing.vm_switching);

        fs::write(&f.lock, b"").unwrap();
        let mut shared = GpuLease::acquire(&f.lock);
        assert!(shared.has_lease());
        assert!(!shared.vm_switching);
        shared.release();
        assert!(!shared.has_lease());

        // Exclusive lock simulates win11-gpu switching/VM active
        let ex_file = File::open(&f.lock).unwrap();
        let rc = unsafe { flock(ex_file.as_raw_fd(), 2 | LOCK_NB) }; // LOCK_EX | LOCK_NB
        assert_eq!(rc, 0);
        let switching = GpuLease::acquire(&f.lock);
        assert!(!switching.has_lease());
        assert!(switching.vm_switching);
        drop(ex_file);
    }
}
