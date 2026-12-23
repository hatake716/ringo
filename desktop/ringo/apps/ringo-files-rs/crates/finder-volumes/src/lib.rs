mod json;

use std::collections::{HashMap, HashSet};
use std::ffi::{CString, OsString};
use std::fmt;
use std::fs;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;

use finder_model::user_dirs;
use gio::prelude::*;
use glib::object::Cast;

use crate::json::JsonValue;

#[derive(Debug, Clone)]
pub struct VolumeError(pub String);

impl fmt::Display for VolumeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for VolumeError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VolumeAction {
    Mounted,
    Unmounted,
    Ejected,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountRecord {
    pub source: String,
    pub mount_point: PathBuf,
    pub fs_type: String,
    pub options: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeDevice {
    pub id: String,
    pub name: String,
    pub icon_name: String,
    pub mount_point: Option<PathBuf>,
    pub device_path: Option<String>,
    pub uuid: Option<String>,
    pub filesystem: Option<String>,
    pub total_bytes: Option<u64>,
    pub free_bytes: Option<u64>,
    pub is_mounted: bool,
    pub is_removable: bool,
    pub is_ejectable: bool,
    pub is_optical: bool,
    pub is_internal: bool,
}

/// Parses `/proc/mounts` (or `/proc/self/mounts`) content, decoding octal escapes like `\040`.
pub fn parse_proc_mounts(content: &str) -> Vec<MountRecord> {
    let mut records = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut fields = trimmed.split_ascii_whitespace();
        let Some(source_raw) = fields.next() else {
            continue;
        };
        let Some(mount_raw) = fields.next() else {
            continue;
        };
        let Some(fs_raw) = fields.next() else {
            continue;
        };
        let Some(opts_raw) = fields.next() else {
            continue;
        };

        records.push(MountRecord {
            source: unescape_proc_mount_str(source_raw),
            mount_point: unescape_proc_mount_path(mount_raw),
            fs_type: unescape_proc_mount_str(fs_raw),
            options: unescape_proc_mount_str(opts_raw),
        });
    }
    records
}

fn unescape_proc_mount_bytes(raw: &str) -> Vec<u8> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && matches!(bytes[i + 1], b'0'..=b'3')
            && matches!(bytes[i + 2], b'0'..=b'7')
            && matches!(bytes[i + 3], b'0'..=b'7')
        {
            let val = ((bytes[i + 1] - b'0') << 6)
                | ((bytes[i + 2] - b'0') << 3)
                | (bytes[i + 3] - b'0');
            out.push(val);
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

fn unescape_proc_mount_path(raw: &str) -> PathBuf {
    PathBuf::from(OsString::from_vec(unescape_proc_mount_bytes(raw)))
}

fn unescape_proc_mount_str(raw: &str) -> String {
    let bytes = unescape_proc_mount_bytes(raw);
    String::from_utf8_lossy(&bytes).into_owned()
}

fn path_matches_prefix(path: &Path, prefix: &str) -> bool {
    let p = Path::new(prefix);
    path == p || path.starts_with(p)
}

fn is_media_mount(path: &Path) -> bool {
    path_matches_prefix(path, "/media") || path_matches_prefix(path, "/run/media")
}

fn is_pseudo_fs(fs_type: &str, mount_point: &Path) -> bool {
    let fs = fs_type.to_ascii_lowercase();
    if fs == "tmpfs" {
        return !is_media_mount(mount_point);
    }
    if fs.starts_with("cgroup") {
        return true;
    }
    matches!(
        fs.as_str(),
        "proc"
            | "sysfs"
            | "devtmpfs"
            | "devpts"
            | "securityfs"
            | "pstore"
            | "efivarfs"
            | "bpf"
            | "autofs"
            | "debugfs"
            | "tracefs"
            | "mqueue"
            | "binfmt_misc"
            | "hugetlbfs"
            | "configfs"
            | "fusectl"
            | "ramfs"
            | "overlay"
            | "squashfs"
            | "rpc_pipefs"
            | "nfsd"
            | "nsfs"
            | "selinuxfs"
            | "swap"
            | "fuse.gvfsd-fuse"
            | "fuse.portal"
            | "fuse.lxcfs"
            | "fuse.appimage"
            | "fuse.snapfuse"
            | "fuse.rofs"
    )
}

fn is_hidden_mount_path(mount_point: &Path, source: &str, home: &Path) -> bool {
    if source.starts_with("/nix/store") || source.starts_with("/dev/zram") {
        return true;
    }
    if path_matches_prefix(mount_point, "/nix/store")
        || path_matches_prefix(mount_point, "/boot")
        || path_matches_prefix(mount_point, "/efi")
        || path_matches_prefix(mount_point, "/proc")
        || path_matches_prefix(mount_point, "/sys")
        || path_matches_prefix(mount_point, "/dev")
        || path_matches_prefix(mount_point, "/tmp")
        || path_matches_prefix(mount_point, "/var/tmp")
        || path_matches_prefix(mount_point, "/snap")
    {
        return true;
    }
    if path_matches_prefix(mount_point, "/run") && !is_media_mount(mount_point) {
        // Keep actual GVfs mount subdirectories under /run/user/<uid>/gvfs/<share>,
        // while excluding the daemon root (/run/user/<uid>/gvfs) and portal docs.
        let s = mount_point.to_string_lossy();
        let is_gvfs_submount = s.contains("/gvfs/") && !s.ends_with("/gvfs");
        if !is_gvfs_submount {
            return true;
        }
    }
    if !home.as_os_str().is_empty()
        && home != Path::new("/")
        && (mount_point.starts_with(home.join(".cache"))
            || mount_point.starts_with(home.join(".local")))
    {
        return true;
    }
    false
}

fn is_network_fs(fs_type: &str) -> bool {
    let fs = fs_type.to_ascii_lowercase();
    matches!(
        fs.as_str(),
        "nfs" | "nfs4" | "cifs" | "smb3" | "smbfs" | "sshfs" | "davfs" | "9p"
    ) || (fs.starts_with("fuse.") && fs != "fuseblk")
}

fn is_optical_fs_or_source(fs_type: &str, source: &str) -> bool {
    let fs = fs_type.to_ascii_lowercase();
    fs == "iso9660"
        || fs == "udf"
        || source.starts_with("/dev/sr")
        || source.starts_with("/dev/cdrom")
}

fn display_name_for_mount(mount_point: &Path, source: &str) -> String {
    if mount_point == Path::new("/") {
        return "File System".to_string();
    }
    if let Some(name) = mount_point
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
    {
        return name.to_string();
    }
    source.to_string()
}

/// Filters raw mount records down to user-visible volumes (excluding pseudo/system mounts).
pub fn filter_user_visible_mounts(records: &[MountRecord], home: &Path) -> Vec<VolumeDevice> {
    let mut devices = Vec::new();
    let mut seen_mounts: HashSet<PathBuf> = HashSet::new();

    for rec in records {
        if is_pseudo_fs(&rec.fs_type, &rec.mount_point) {
            continue;
        }
        if is_hidden_mount_path(&rec.mount_point, &rec.source, home) {
            continue;
        }
        if !seen_mounts.insert(rec.mount_point.clone()) {
            continue;
        }

        let is_optical = is_optical_fs_or_source(&rec.fs_type, &rec.source);
        let is_net = is_network_fs(&rec.fs_type);
        let is_removable = is_optical || is_media_mount(&rec.mount_point);
        let is_ejectable = is_removable;
        let is_internal = !is_removable
            && !is_net
            && (rec.mount_point == Path::new("/")
                || (!home.as_os_str().is_empty() && home.starts_with(&rec.mount_point))
                || rec.source.starts_with("/dev/"));

        let icon_name = choose_icon_name(is_optical, is_net, is_removable);
        let device_path = rec.source.starts_with("/dev/").then(|| rec.source.clone());

        devices.push(VolumeDevice {
            id: format!("mount:{}", rec.mount_point.display()),
            name: display_name_for_mount(&rec.mount_point, &rec.source),
            icon_name,
            mount_point: Some(rec.mount_point.clone()),
            device_path,
            uuid: None,
            filesystem: (!rec.fs_type.is_empty()).then(|| rec.fs_type.clone()),
            total_bytes: None,
            free_bytes: None,
            is_mounted: true,
            is_removable,
            is_ejectable,
            is_optical,
            is_internal,
        });
    }

    devices
}

fn choose_icon_name(is_optical: bool, is_network: bool, is_removable: bool) -> String {
    if is_optical {
        "media-optical".to_string()
    } else if is_network {
        "folder-remote".to_string()
    } else if is_removable {
        "drive-removable-media".to_string()
    } else {
        "drive-harddisk".to_string()
    }
}

/// Derives the parent whole-disk block device from a partition device path.
///
/// Examples:
/// - `/dev/sdb1` -> `Some("/dev/sdb")`
/// - `/dev/nvme0n1p2` -> `Some("/dev/nvme0n1")`
/// - `/dev/mmcblk0p2` -> `Some("/dev/mmcblk0")`
/// - `/dev/loop0` -> `Some("/dev/loop0")`
pub fn parent_block_device(device_path: &str) -> Option<String> {
    let rest = device_path.strip_prefix("/dev/")?;
    if rest.is_empty() {
        return None;
    }

    let p_partition_prefixes = [
        "nvme", "mmcblk", "loop", "nbd", "md", "zram", "ram", "drbd",
    ];
    if p_partition_prefixes.iter().any(|p| rest.starts_with(p)) {
        if let Some((prefix, suffix)) = rest.rsplit_once('p') {
            if !prefix.is_empty()
                && prefix.as_bytes().last().is_some_and(u8::is_ascii_digit)
                && !suffix.is_empty()
                && suffix.bytes().all(|b| b.is_ascii_digit())
            {
                return Some(format!("/dev/{prefix}"));
            }
        }
        return Some(device_path.to_string());
    }

    let letter_disk_prefixes = ["xvd", "dasd", "sd", "hd", "vd"];
    if letter_disk_prefixes.iter().any(|p| rest.starts_with(p)) {
        let trimmed = rest.trim_end_matches(|c: char| c.is_ascii_digit());
        if trimmed.len() >= 3
            && trimmed.len() < rest.len()
            && trimmed.as_bytes().last().is_some_and(u8::is_ascii_lowercase)
        {
            return Some(format!("/dev/{trimmed}"));
        }
    }

    Some(device_path.to_string())
}

#[derive(Debug, Clone)]
struct LsblkEntry {
    path: String,
    name: String,
    label: Option<String>,
    uuid: Option<String>,
    fstype: Option<String>,
    size: Option<u64>,
    rm: bool,
    hotplug: bool,
    tran: Option<String>,
    dev_type: String,
    mountpoint: Option<PathBuf>,
    has_children: bool,
}

fn query_lsblk() -> Vec<LsblkEntry> {
    let Ok(output) = Command::new("lsblk")
        .env("LC_ALL", "C")
        .args([
            "-J",
            "-b",
            "-o",
            "NAME,KNAME,PATH,LABEL,UUID,FSTYPE,SIZE,RM,HOTPLUG,TRAN,TYPE,MOUNTPOINT",
        ])
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&output.stdout);
    parse_lsblk_json(&text)
}

fn parse_lsblk_json(text: &str) -> Vec<LsblkEntry> {
    let Ok(root) = JsonValue::parse(text) else {
        return Vec::new();
    };
    let Some(devices) = root.get("blockdevices").and_then(JsonValue::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for node in devices {
        collect_lsblk_node(node, false, false, None, &mut out, &mut seen);
    }
    out
}

fn collect_lsblk_node(
    node: &JsonValue,
    parent_rm: bool,
    parent_hotplug: bool,
    parent_tran: Option<&str>,
    out: &mut Vec<LsblkEntry>,
    seen: &mut HashSet<String>,
) {
    let name = node
        .get("name")
        .and_then(JsonValue::as_str)
        .unwrap_or_default()
        .to_string();
    let path = node
        .get("path")
        .and_then(JsonValue::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| format!("/dev/{name}"));
    let rm = node.get("rm").and_then(JsonValue::as_bool).unwrap_or(false) || parent_rm;
    let hotplug = node
        .get("hotplug")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false)
        || parent_hotplug;
    let tran = node
        .get("tran")
        .and_then(JsonValue::as_str)
        .map(str::to_string)
        .or_else(|| parent_tran.map(str::to_string));
    let children = node.get("children").and_then(JsonValue::as_array);
    let has_children = children.is_some_and(|c| !c.is_empty());

    if !path.is_empty() && seen.insert(path.clone()) {
        let mountpoint = node
            .get("mountpoint")
            .and_then(JsonValue::as_str)
            .filter(|s| !s.is_empty() && *s != "[SWAP]")
            .map(PathBuf::from);
        out.push(LsblkEntry {
            path,
            name,
            label: node
                .get("label")
                .and_then(JsonValue::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            uuid: node
                .get("uuid")
                .and_then(JsonValue::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            fstype: node
                .get("fstype")
                .and_then(JsonValue::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            size: node.get("size").and_then(JsonValue::as_u64),
            rm,
            hotplug,
            tran: tran.clone(),
            dev_type: node
                .get("type")
                .and_then(JsonValue::as_str)
                .unwrap_or_default()
                .to_string(),
            mountpoint,
            has_children,
        });
    }

    if let Some(kids) = children {
        for child in kids {
            collect_lsblk_node(child, rm, hotplug, tran.as_deref(), out, seen);
        }
    }
}

fn statvfs_bytes(path: &Path) -> (Option<u64>, Option<u64>) {
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return (None, None);
    };
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if rc != 0 {
        return (None, None);
    }
    let frsize = if stat.f_frsize > 0 {
        stat.f_frsize as u64
    } else {
        stat.f_bsize as u64
    };
    let total = (stat.f_blocks as u64).saturating_mul(frsize);
    let free = (stat.f_bavail as u64).saturating_mul(frsize);
    (Some(total), Some(free))
}

fn icon_name_from_gio(icon: &gio::Icon) -> Option<String> {
    if let Some(themed) = icon.downcast_ref::<gio::ThemedIcon>() {
        if let Some(first) = themed.names().into_iter().next() {
            return Some(first.to_string());
        }
    }
    None
}

fn is_non_mountable_lsblk_fs(fstype: &str) -> bool {
    matches!(
        fstype.to_ascii_lowercase().as_str(),
        "swap" | "linux_raid_member" | "lvm2_member" | "crypto_luks" | "squashfs" | "zfs_member"
    )
}

fn find_matching_device_index(
    devices: &[VolumeDevice],
    mount_point: Option<&Path>,
    device_path: Option<&str>,
    uuid: Option<&str>,
) -> Option<usize> {
    if let Some(mp) = mount_point {
        if let Some(idx) = devices
            .iter()
            .position(|d| d.mount_point.as_deref() == Some(mp))
        {
            return Some(idx);
        }
    }
    if let Some(dp) = device_path {
        if let Some(idx) = devices
            .iter()
            .position(|d| d.device_path.as_deref() == Some(dp))
        {
            return Some(idx);
        }
    }
    if let Some(u) = uuid {
        if let Some(idx) = devices.iter().position(|d| d.uuid.as_deref() == Some(u)) {
            return Some(idx);
        }
    }
    None
}

/// Lists mounted and mountable volumes by combining `/proc/mounts`, `lsblk`, `gio::VolumeMonitor`, and `statvfs`.
pub fn list_volumes() -> Vec<VolumeDevice> {
    let home = user_dirs().home;
    let proc_records = fs::read_to_string("/proc/mounts")
        .map(|s| parse_proc_mounts(&s))
        .unwrap_or_default();
    let mut devices = filter_user_visible_mounts(&proc_records, &home);

    let lsblk_entries = query_lsblk();
    let lsblk_by_path: HashMap<&str, &LsblkEntry> = lsblk_entries
        .iter()
        .map(|e| (e.path.as_str(), e))
        .collect();

    // Enrich /proc/mounts entries with lsblk metadata.
    for dev in &mut devices {
        if let Some(ref dp) = dev.device_path {
            if let Some(info) = lsblk_by_path.get(dp.as_str()) {
                if dev.uuid.is_none() {
                    dev.uuid = info.uuid.clone();
                }
                if dev.filesystem.is_none() {
                    dev.filesystem = info.fstype.clone();
                }
                if dev.total_bytes.is_none() {
                    dev.total_bytes = info.size;
                }
                if dev.mount_point.as_deref() != Some(Path::new("/")) {
                    if let Some(ref label) = info.label {
                        if !label.is_empty() {
                            dev.name = label.clone();
                        }
                    }
                }
                let usb_or_rm = info.rm || info.hotplug || info.tran.as_deref() == Some("usb");
                let optical = info.dev_type == "rom" || dev.is_optical;
                if usb_or_rm || optical {
                    dev.is_removable = true;
                    dev.is_ejectable = true;
                    dev.is_optical = optical;
                    dev.is_internal = false;
                    dev.icon_name = choose_icon_name(dev.is_optical, false, true);
                }
            }
        }
    }

    // Merge GIO VolumeMonitor volumes & mounts (best-effort in headless environments).
    let monitor = gio::VolumeMonitor::get();
    for vol in monitor.volumes() {
        let name = vol.name().to_string();
        let uuid = vol.uuid().map(|s| s.to_string());
        let dev_path = vol.identifier("unix-device").map(|s| s.to_string());
        let mount = vol.get_mount();
        let mount_point = mount.as_ref().and_then(|m| m.root().path());

        if let Some(ref mp) = mount_point {
            if is_hidden_mount_path(mp, dev_path.as_deref().unwrap_or(""), &home) {
                continue;
            }
        }

        let drive = vol.drive();
        let gio_removable = drive
            .as_ref()
            .is_some_and(|d| d.is_removable() || d.is_media_removable());
        let gio_ejectable = vol.can_eject()
            || drive
                .as_ref()
                .is_some_and(|d| d.can_eject() || d.can_stop());
        let gio_icon = icon_name_from_gio(&vol.icon());
        let gio_optical = gio_icon
            .as_deref()
            .is_some_and(|n| n.contains("optical"))
            || dev_path
                .as_deref()
                .is_some_and(|p| p.starts_with("/dev/sr") || p.starts_with("/dev/cdrom"));

        if let Some(idx) = find_matching_device_index(
            &devices,
            mount_point.as_deref(),
            dev_path.as_deref(),
            uuid.as_deref(),
        ) {
            let existing = &mut devices[idx];
            if !name.is_empty() && existing.mount_point.as_deref() != Some(Path::new("/")) {
                existing.name = name;
            }
            if existing.uuid.is_none() {
                existing.uuid = uuid;
            }
            if existing.device_path.is_none() {
                existing.device_path = dev_path;
            }
            if let Some(icon) = gio_icon {
                existing.icon_name = icon;
            }
            if gio_removable {
                existing.is_removable = true;
                existing.is_internal = false;
            }
            if gio_ejectable {
                existing.is_ejectable = true;
            }
            if gio_optical {
                existing.is_optical = true;
                existing.is_internal = false;
            }
            continue;
        }

        if mount.is_none() && !vol.can_mount() {
            continue;
        }

        let lsblk_info = dev_path.as_deref().and_then(|p| lsblk_by_path.get(p).copied());
        let is_removable = gio_removable
            || gio_optical
            || lsblk_info.is_some_and(|i| i.rm || i.hotplug || i.tran.as_deref() == Some("usb"));
        let is_ejectable = gio_ejectable || is_removable;
        let is_mounted = mount.is_some();

        let id = dev_path
            .clone()
            .map(|p| format!("volume:{p}"))
            .or_else(|| uuid.clone().map(|u| format!("uuid:{u}")))
            .unwrap_or_else(|| format!("gio:{name}"));

        devices.push(VolumeDevice {
            id,
            name: if name.is_empty() {
                "Untitled Volume".to_string()
            } else {
                name
            },
            icon_name: gio_icon
                .unwrap_or_else(|| choose_icon_name(gio_optical, false, is_removable)),
            mount_point,
            device_path: dev_path,
            uuid,
            filesystem: lsblk_info.and_then(|i| i.fstype.clone()),
            total_bytes: lsblk_info.and_then(|i| i.size),
            free_bytes: None,
            is_mounted,
            is_removable,
            is_ejectable,
            is_optical: gio_optical,
            is_internal: !is_removable,
        });
    }

    for mount in monitor.mounts() {
        if mount.is_shadowed() {
            continue;
        }
        let mount_point = mount
            .root()
            .path()
            .or_else(|| mount.default_location().path());
        let Some(ref mp) = mount_point else {
            continue;
        };
        if is_hidden_mount_path(mp, "", &home) {
            continue;
        }
        if find_matching_device_index(&devices, Some(mp), None, None).is_some() {
            continue;
        }
        let name = mount.name().to_string();
        let uuid = mount.uuid().map(|s| s.to_string());
        let icon = icon_name_from_gio(&mount.icon()).unwrap_or_else(|| "folder-remote".into());
        let can_eject = mount.can_eject();
        let is_network = mp.to_string_lossy().contains("/gvfs/");

        devices.push(VolumeDevice {
            id: format!("mount:{}", mp.display()),
            name: if name.is_empty() {
                display_name_for_mount(mp, "")
            } else {
                name
            },
            icon_name: icon,
            mount_point: Some(mp.clone()),
            device_path: None,
            uuid,
            filesystem: None,
            total_bytes: None,
            free_bytes: None,
            is_mounted: true,
            is_removable: can_eject,
            is_ejectable: can_eject || mount.can_unmount(),
            is_optical: false,
            is_internal: !can_eject && !is_network,
        });
    }

    // Headless fallback for unmounted removable filesystems reported by lsblk.
    for info in &lsblk_entries {
        if info.mountpoint.is_some() || info.has_children {
            continue;
        }
        let Some(ref fstype) = info.fstype else {
            continue;
        };
        if is_non_mountable_lsblk_fs(fstype) {
            continue;
        }
        let is_optical = info.dev_type == "rom";
        let is_removable =
            info.rm || info.hotplug || info.tran.as_deref() == Some("usb") || is_optical;
        if !is_removable {
            continue;
        }
        if find_matching_device_index(&devices, None, Some(&info.path), info.uuid.as_deref())
            .is_some()
        {
            continue;
        }
        let name = info
            .label
            .clone()
            .unwrap_or_else(|| info.name.clone());
        devices.push(VolumeDevice {
            id: format!("volume:{}", info.path),
            name,
            icon_name: choose_icon_name(is_optical, false, true),
            mount_point: None,
            device_path: Some(info.path.clone()),
            uuid: info.uuid.clone(),
            filesystem: Some(fstype.clone()),
            total_bytes: info.size,
            free_bytes: None,
            is_mounted: false,
            is_removable: true,
            is_ejectable: true,
            is_optical,
            is_internal: false,
        });
    }

    // Populate statvfs space metrics for all mounted entries.
    for dev in &mut devices {
        if dev.is_mounted {
            if let Some(ref mp) = dev.mount_point {
                let (total, free) = statvfs_bytes(mp);
                if total.is_some() {
                    dev.total_bytes = total;
                }
                dev.free_bytes = free;
            }
        }
    }

    devices.sort_by(|a, b| {
        a.is_internal
            .cmp(&b.is_internal)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });

    devices
}

fn parse_udisksctl_mount_output(stdout: &str) -> Option<PathBuf> {
    for line in stdout.lines() {
        if let Some((_, after)) = line.split_once(" at ") {
            let trimmed = after.trim().trim_end_matches('.');
            if !trimmed.is_empty() {
                return Some(PathBuf::from(trimmed));
            }
        }
    }
    None
}

fn format_command_error(action: &str, output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !stderr.is_empty() {
        stderr
    } else if !stdout.is_empty() {
        stdout
    } else {
        format!("{action} failed with exit status {}", output.status)
    }
}

/// Mounts a volume via `udisksctl mount -b <device>` and returns the resulting mount point.
pub fn mount_volume(dev: &VolumeDevice) -> Result<Option<PathBuf>, VolumeError> {
    if dev.is_mounted && dev.mount_point.is_some() {
        return Ok(dev.mount_point.clone());
    }
    let Some(device_path) = dev.device_path.as_deref().filter(|s| !s.is_empty()) else {
        return Err(VolumeError(
            "Cannot mount volume without a block device path".into(),
        ));
    };

    let output = Command::new("udisksctl")
        .env("LC_ALL", "C")
        .args(["mount", "-b", device_path])
        .output()
        .map_err(|e| VolumeError(format!("Failed to execute udisksctl: {e}")))?;

    if !output.status.success() {
        return Err(VolumeError(format_command_error(
            "udisksctl mount",
            &output,
        )));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let parsed = parse_udisksctl_mount_output(&stdout).or_else(|| {
        fs::read_to_string("/proc/mounts").ok().and_then(|content| {
            parse_proc_mounts(&content)
                .into_iter()
                .find(|r| r.source == device_path)
                .map(|r| r.mount_point)
        })
    });

    Ok(parsed)
}

fn unmount_non_block_mount(mount_point: &Path) -> Result<(), VolumeError> {
    if let Ok(output) = Command::new("gio")
        .env("LC_ALL", "C")
        .arg("mount")
        .arg("-u")
        .arg(mount_point)
        .output()
    {
        if output.status.success() {
            return Ok(());
        }
    }

    for bin in ["fusermount3", "fusermount"] {
        if let Ok(output) = Command::new(bin)
            .env("LC_ALL", "C")
            .arg("-u")
            .arg(mount_point)
            .output()
        {
            if output.status.success() {
                return Ok(());
            }
        }
    }

    let output = Command::new("umount")
        .env("LC_ALL", "C")
        .arg(mount_point)
        .output()
        .map_err(|e| VolumeError(format!("Failed to unmount {}: {e}", mount_point.display())))?;

    if output.status.success() {
        Ok(())
    } else {
        Err(VolumeError(format_command_error("umount", &output)))
    }
}

fn is_poweroff_unsupported_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("notsupported")
        || lower.contains("does not support")
        || lower.contains("cannot be powered off")
        || lower.contains("canpoweroff")
}

/// Unmounts a mounted volume and, for ejectable/removable drives, safely powers off or ejects.
pub fn unmount_or_eject_volume(dev: &VolumeDevice) -> Result<VolumeAction, VolumeError> {
    let mut did_unmount = false;

    if dev.is_mounted {
        if let Some(ref dev_path) = dev.device_path {
            let output = Command::new("udisksctl")
                .env("LC_ALL", "C")
                .args(["unmount", "-b", dev_path])
                .output()
                .map_err(|e| VolumeError(format!("Failed to execute udisksctl: {e}")))?;

            if !output.status.success() {
                let err_msg = format_command_error("udisksctl unmount", &output);
                if let Some(ref mp) = dev.mount_point {
                    if unmount_non_block_mount(mp).is_ok() {
                        did_unmount = true;
                    } else {
                        return Err(VolumeError(err_msg));
                    }
                } else {
                    return Err(VolumeError(err_msg));
                }
            } else {
                did_unmount = true;
            }
        } else if let Some(ref mp) = dev.mount_point {
            unmount_non_block_mount(mp)?;
            did_unmount = true;
        } else {
            return Err(VolumeError(
                "Mounted volume has neither device path nor mount point".into(),
            ));
        }
    }

    if dev.is_ejectable || dev.is_removable {
        if let Some(ref dev_path) = dev.device_path {
            let parent = parent_block_device(dev_path).unwrap_or_else(|| dev_path.clone());
            if dev.is_optical {
                match Command::new("eject").env("LC_ALL", "C").arg(&parent).output() {
                    Ok(output) if output.status.success() => return Ok(VolumeAction::Ejected),
                    Ok(output) => {
                        return Err(VolumeError(format_command_error("eject", &output)));
                    }
                    Err(e) => {
                        if did_unmount {
                            return Ok(VolumeAction::Unmounted);
                        }
                        return Err(VolumeError(format!("Failed to execute eject: {e}")));
                    }
                }
            }

            let output = Command::new("udisksctl")
                .env("LC_ALL", "C")
                .args(["power-off", "-b", &parent])
                .output()
                .map_err(|e| VolumeError(format!("Failed to execute udisksctl: {e}")))?;

            if output.status.success() {
                return Ok(VolumeAction::Ejected);
            }
            let err_msg = format_command_error("udisksctl power-off", &output);
            if did_unmount && is_poweroff_unsupported_error(&err_msg) {
                return Ok(VolumeAction::Unmounted);
            }
            return Err(VolumeError(err_msg));
        }
    }

    Ok(VolumeAction::Unmounted)
}

/// Connects to `gio::VolumeMonitor` change signals and invokes `on_change` on updates.
pub fn connect_volume_monitor(
    on_change: Box<dyn Fn() + 'static>,
) -> Option<gio::VolumeMonitor> {
    let monitor = gio::VolumeMonitor::get();
    let cb = Rc::new(on_change);

    {
        let cb = Rc::clone(&cb);
        monitor.connect_mount_added(move |_, _| cb());
    }
    {
        let cb = Rc::clone(&cb);
        monitor.connect_mount_removed(move |_, _| cb());
    }
    {
        let cb = Rc::clone(&cb);
        monitor.connect_volume_added(move |_, _| cb());
    }
    {
        let cb = Rc::clone(&cb);
        monitor.connect_volume_removed(move |_, _| cb());
    }
    {
        let cb = Rc::clone(&cb);
        monitor.connect_drive_connected(move |_, _| cb());
    }
    {
        let cb = Rc::clone(&cb);
        monitor.connect_drive_disconnected(move |_, _| cb());
    }

    Some(monitor)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_proc_mounts_handles_spaces_and_octal_escapes() {
        let sample = "\
/dev/nvme0n1p2 / ext4 rw,noatime 0 0
/dev/sdb1 /media/takeshi/My\\040USB\\040Drive vfat rw,nosuid,nodev 0 0
/dev/sdc1 /run/media/takeshi/Tab\\011And\\134Slash exfat rw 0 0
# comment line
malformed_only_two fields
";
        let records = parse_proc_mounts(sample);
        assert_eq!(records.len(), 3);
        assert_eq!(records[0].source, "/dev/nvme0n1p2");
        assert_eq!(records[0].mount_point, PathBuf::from("/"));
        assert_eq!(records[0].fs_type, "ext4");
        assert_eq!(records[1].source, "/dev/sdb1");
        assert_eq!(
            records[1].mount_point,
            PathBuf::from("/media/takeshi/My USB Drive")
        );
        assert_eq!(records[1].fs_type, "vfat");
        assert_eq!(
            records[2].mount_point,
            PathBuf::from("/run/media/takeshi/Tab\tAnd\\Slash")
        );
    }

    #[test]
    fn filter_user_visible_mounts_excludes_system_and_keeps_user_media() {
        let sample = "\
/dev/nvme0n1p2 / ext4 rw,noatime 0 0
proc /proc proc rw,nosuid,nodev,noexec 0 0
sysfs /sys sysfs rw,nosuid,nodev,noexec 0 0
devtmpfs /dev devtmpfs rw,nosuid 0 0
cgroup2 /sys/fs/cgroup cgroup2 rw 0 0
overlay /var/lib/docker/overlay2 overlay rw 0 0
/dev/loop1 /snap/core/123 squashfs ro 0 0
tmpfs /run tmpfs rw 0 0
tmpfs /run/media/takeshi/RAMDisk tmpfs rw 0 0
tmpfs /media/Scratch tmpfs rw 0 0
/dev/nvme0n1p2 /nix/store ext4 ro 0 0
/nix/store/abc-icons/share/icons /usr/share/icons fuse ro 0 0
/dev/nvme0n1p1 /boot vfat rw 0 0
/dev/nvme0n1p1 /boot/efi vfat rw 0 0
/dev/zram1 /tmp ext4 rw 0 0
gvfsd-fuse /run/user/1000/gvfs fuse.gvfsd-fuse rw 0 0
portal /run/user/1000/doc fuse.portal rw 0 0
/dev/sdb1 /run/media/takeshi/Backup\\040Disk exfat rw 0 0
googledrive: /mnt/googledrive fuse.rclone rw 0 0
/dev/sr0 /media/takeshi/DVD iso9660 ro 0 0
";
        let records = parse_proc_mounts(sample);
        let visible = filter_user_visible_mounts(&records, Path::new("/home/takeshi"));
        let mount_points: Vec<PathBuf> = visible
            .iter()
            .filter_map(|d| d.mount_point.clone())
            .collect();

        assert_eq!(
            mount_points,
            vec![
                PathBuf::from("/"),
                PathBuf::from("/run/media/takeshi/RAMDisk"),
                PathBuf::from("/media/Scratch"),
                PathBuf::from("/run/media/takeshi/Backup Disk"),
                PathBuf::from("/mnt/googledrive"),
                PathBuf::from("/media/takeshi/DVD"),
            ]
        );

        assert!(visible[0].is_internal);
        assert!(!visible[0].is_removable);

        assert!(visible[3].is_removable);
        assert!(visible[3].is_ejectable);
        assert!(!visible[3].is_internal);
        assert_eq!(visible[3].name, "Backup Disk");
        assert_eq!(visible[3].device_path.as_deref(), Some("/dev/sdb1"));

        assert!(!visible[4].is_internal);
        assert_eq!(visible[4].device_path, None);
        assert_eq!(visible[4].icon_name, "folder-remote");

        assert!(visible[5].is_optical);
        assert!(visible[5].is_ejectable);
        assert_eq!(visible[5].icon_name, "media-optical");
    }

    #[test]
    fn parent_block_device_handles_sd_nvme_mmcblk_and_loop() {
        assert_eq!(
            parent_block_device("/dev/sda1").as_deref(),
            Some("/dev/sda")
        );
        assert_eq!(
            parent_block_device("/dev/sdb12").as_deref(),
            Some("/dev/sdb")
        );
        assert_eq!(
            parent_block_device("/dev/sda").as_deref(),
            Some("/dev/sda")
        );
        assert_eq!(
            parent_block_device("/dev/nvme0n1p1").as_deref(),
            Some("/dev/nvme0n1")
        );
        assert_eq!(
            parent_block_device("/dev/nvme0n1p12").as_deref(),
            Some("/dev/nvme0n1")
        );
        assert_eq!(
            parent_block_device("/dev/nvme0n1").as_deref(),
            Some("/dev/nvme0n1")
        );
        assert_eq!(
            parent_block_device("/dev/mmcblk0p2").as_deref(),
            Some("/dev/mmcblk0")
        );
        assert_eq!(
            parent_block_device("/dev/mmcblk0").as_deref(),
            Some("/dev/mmcblk0")
        );
        assert_eq!(
            parent_block_device("/dev/loop0").as_deref(),
            Some("/dev/loop0")
        );
        assert_eq!(
            parent_block_device("/dev/loop0p1").as_deref(),
            Some("/dev/loop0")
        );
        assert_eq!(
            parent_block_device("/dev/sr0").as_deref(),
            Some("/dev/sr0")
        );
        assert_eq!(parent_block_device("sda1"), None);
    }

    #[test]
    fn parse_udisksctl_mount_output_extracts_path() {
        assert_eq!(
            parse_udisksctl_mount_output("Mounted /dev/sdb1 at /run/media/takeshi/My USB.\n"),
            Some(PathBuf::from("/run/media/takeshi/My USB"))
        );
        assert_eq!(parse_udisksctl_mount_output("unexpected"), None);
    }

    #[test]
    fn parse_lsblk_json_propagates_usb_attributes() {
        let sample = r#"{
            "blockdevices": [
                {
                    "name": "sdb",
                    "path": "/dev/sdb",
                    "label": null,
                    "uuid": null,
                    "fstype": null,
                    "size": 32000000000,
                    "rm": true,
                    "hotplug": true,
                    "tran": "usb",
                    "type": "disk",
                    "mountpoint": null,
                    "children": [
                        {
                            "name": "sdb1",
                            "path": "/dev/sdb1",
                            "label": "FLASH",
                            "uuid": "ABCD-1234",
                            "fstype": "exfat",
                            "size": 31999000000,
                            "rm": false,
                            "hotplug": false,
                            "tran": null,
                            "type": "part",
                            "mountpoint": null
                        }
                    ]
                }
            ]
        }"#;
        let entries = parse_lsblk_json(sample);
        assert_eq!(entries.len(), 2);
        let part = &entries[1];
        assert_eq!(part.path, "/dev/sdb1");
        assert_eq!(part.label.as_deref(), Some("FLASH"));
        assert!(part.rm);
        assert!(part.hotplug);
        assert_eq!(part.tran.as_deref(), Some("usb"));
    }

    #[test]
    fn list_volumes_and_monitor_work_without_panicking() {
        let vols = list_volumes();
        let root = vols
            .iter()
            .find(|v| v.mount_point.as_deref() == Some(Path::new("/")));
        if let Some(root_vol) = root {
            assert!(root_vol.is_mounted);
            assert!(root_vol.total_bytes.unwrap_or(0) > 0);
            assert!(root_vol.free_bytes.is_some());
        }
        for v in &vols {
            if let Some(ref mp) = v.mount_point {
                assert!(!path_matches_prefix(mp, "/nix/store"));
                assert!(!path_matches_prefix(mp, "/proc"));
                assert!(!path_matches_prefix(mp, "/sys"));
            }
        }
        let monitor = connect_volume_monitor(Box::new(|| {}));
        assert!(monitor.is_some());
    }
}
