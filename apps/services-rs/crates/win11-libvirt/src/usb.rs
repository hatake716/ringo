//! Live USB host-device selection for the win11 system domain.

use crate::ffi::{Connection, Domain, VIR_DOMAIN_AFFECT_LIVE};
use roxmltree::{Document, Node};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const URI: &str = "qemu:///system";
pub const DOMAIN: &str = "win11";
pub const SUDO: &str = "/run/wrappers/bin/sudo";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Device {
    pub port: String,
    pub bus: u32,
    pub address: u32,
    pub vendor: String,
    pub product: String,
    pub inode: u64,
    pub name: String,
    pub sensitive: bool,
    pub blocked: String,
    pub attached: bool,
    pub xml: String,
    pub guest_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceIdentity {
    Missing {
        guest_id: String,
        xml: String,
    },
    Present {
        port: String,
        bus: u32,
        address: u32,
        vendor: String,
        product: String,
        inode: u64,
    },
}

impl Device {
    pub fn missing(&self) -> bool {
        self.port.is_empty()
    }

    pub fn identity(&self) -> DeviceIdentity {
        if self.missing() {
            DeviceIdentity::Missing {
                guest_id: self.guest_id.clone(),
                xml: self.xml.clone(),
            }
        } else {
            DeviceIdentity::Present {
                port: self.port.clone(),
                bus: self.bus,
                address: self.address,
                vendor: self.vendor.clone(),
                product: self.product.clone(),
                inode: self.inode,
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HelperRequest {
    pub device: Device,
    pub wanted: bool,
}

pub struct SysPaths {
    pub usb_root: PathBuf,
    pub block_root: PathBuf,
    pub btrfs_root: PathBuf,
    pub mountinfo: PathBuf,
    pub swaps: PathBuf,
}

impl Default for SysPaths {
    fn default() -> Self {
        Self {
            usb_root: PathBuf::from("/sys/bus/usb/devices"),
            block_root: PathBuf::from("/sys/class/block"),
            btrfs_root: PathBuf::from("/sys/fs/btrfs"),
            mountinfo: PathBuf::from("/proc/self/mountinfo"),
            swaps: PathBuf::from("/proc/swaps"),
        }
    }
}

fn read_text_lossy(path: &Path) -> Result<String, std::io::Error> {
    let bytes = fs::read(path)?;
    Ok(String::from_utf8_lossy(&bytes).trim().to_string())
}

fn read_text_or_empty(path: &Path) -> String {
    read_text_lossy(path).unwrap_or_default()
}

fn resolve_name(path: &Path) -> Option<String> {
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    target.file_name().map(|n| n.to_string_lossy().into_owned())
}

/// Include whole disks and partitions used by filesystems, swap, MD or DM.
fn storage_usage(paths: &SysPaths) -> io::Result<HashMap<PathBuf, bool>> {
    let mut mount_ids = HashSet::new();
    let mut used_names = HashSet::new();
    let mut mark_source = |source: &str| {
        if source.starts_with("/dev/") {
            if let Some(name) = resolve_name(Path::new(source)) {
                used_names.insert(name);
            }
        }
    };

    for line in read_text_lossy(&paths.mountinfo)?.lines() {
        let (fields, fs_part) = line.split_once(" - ").ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "invalid mountinfo record")
        })?;
        let device = fields.split_whitespace().nth(2).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "mountinfo record missing device")
        })?;
        mount_ids.insert(device.to_owned());
        if let Some(source) = fs_part.split_whitespace().nth(1) {
            mark_source(source);
        }
    }

    for line in read_text_lossy(&paths.swaps)?.lines().skip(1) {
        if let Some(source) = line.split_whitespace().next() {
            mark_source(source);
        }
    }

    if let Ok(entries) = fs::read_dir(&paths.btrfs_root) {
        for entry in entries.flatten() {
            let devs_dir = entry.path().join("devices");
            if let Ok(devs) = fs::read_dir(devs_dir) {
                for dev in devs.flatten() {
                    if let Some(name) = resolve_name(&dev.path()) {
                        used_names.insert(name);
                    }
                }
            }
        }
    }

    let mut disks = HashMap::new();
    for entry in fs::read_dir(&paths.block_root)? {
        let entry = entry?;
        let block = entry.path();
        let block_name = entry.file_name().to_string_lossy().into_owned();
        let resolved = match fs::canonicalize(&block) {
            Ok(path) => path,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        let busy = (|| -> io::Result<bool> {
            Ok(used_names.contains(&block_name)
                || mount_ids.contains(&read_text_lossy(&block.join("dev"))?)
                || fs::read_dir(block.join("holders"))?.next().transpose()?.is_some())
        })();
        let busy = match busy {
            Ok(busy) => busy,
            Err(e) if e.kind() == io::ErrorKind::NotFound && !block.try_exists()? => continue,
            Err(e) => return Err(e),
        };
        disks.insert(resolved, busy);
    }

    Ok(disks)
}

pub fn host_devices(paths: &SysPaths) -> Result<Vec<Device>, String> {
    let disks = storage_usage(paths).map_err(|e| format!("ホストのディスク使用状況を確認できません。{e}"))?;
    let mut devices = Vec::new();

    let entries = fs::read_dir(&paths.usb_root)
        .map_err(|e| format!("USB 接続を確認または変更できません。{e}"))?;
    for entry in entries.flatten() {
        let port = entry.file_name().to_string_lossy().into_owned();
        if port.contains(':') || !port.contains('-') {
            continue; // Interfaces and root hubs
        }
        let path = entry.path();
        let Ok(usb_class) = read_text_lossy(&path.join("bDeviceClass")) else {
            continue;
        };

        let mut classes: HashSet<String> = HashSet::new();
        if let Ok(sub_entries) = fs::read_dir(&path) {
            for sub in sub_entries.flatten() {
                let sub_name = sub.file_name().to_string_lossy().into_owned();
                if sub_name.contains(':') {
                    if let Ok(cls) = read_text_lossy(&sub.path().join("bInterfaceClass")) {
                        classes.insert(cls);
                    }
                }
            }
        }
        if usb_class == "09" || classes.contains("09") {
            continue;
        }

        let Ok(vendor) = read_text_lossy(&path.join("idVendor")) else {
            continue;
        };
        let Ok(product) = read_text_lossy(&path.join("idProduct")) else {
            continue;
        };
        let Ok(bus_str) = read_text_lossy(&path.join("busnum")) else {
            continue;
        };
        let Ok(addr_str) = read_text_lossy(&path.join("devnum")) else {
            continue;
        };
        let (Ok(bus), Ok(address)) = (bus_str.parse::<u32>(), addr_str.parse::<u32>()) else {
            continue;
        };
        let Ok(real) = fs::canonicalize(&path) else {
            continue;
        };
        let Ok(meta) = fs::metadata(&real) else {
            continue;
        };
        let inode = meta.ino();

        let manufacturer = read_text_or_empty(&path.join("manufacturer"));
        let product_name = read_text_or_empty(&path.join("product"));
        let mut parts = Vec::new();
        if !manufacturer.is_empty() {
            parts.push(manufacturer);
        }
        if !product_name.is_empty() {
            parts.push(product_name);
        }
        let name = if parts.is_empty() {
            format!("USB {vendor}:{product}")
        } else {
            parts.join(" ")
        };

        let storage_flags: Vec<bool> = disks
            .iter()
            .filter(|(block, _)| block.starts_with(&real))
            .map(|(_, &busy)| busy)
            .collect();

        let is_sensitive_class = matches!(usb_class.as_str(), "03" | "08" | "e0")
            || classes
                .iter()
                .any(|c| matches!(c.as_str(), "03" | "08" | "e0"));
        let sensitive = !storage_flags.is_empty() || is_sensitive_class;
        let blocked = if storage_flags.iter().any(|&b| b) {
            "ホストが使用中のディスクです".to_string()
        } else {
            String::new()
        };

        devices.push(Device {
            port,
            bus,
            address,
            vendor,
            product,
            inode,
            name,
            sensitive,
            blocked,
            attached: false,
            xml: String::new(),
            guest_id: String::new(),
        });
    }

    devices.sort_by_key(|d| (d.bus, d.address));
    Ok(devices)
}

fn parse_u32_auto(s: &str) -> Option<u32> {
    let s = s.trim();
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).ok()
    } else if let Some(oct) = s.strip_prefix("0o").or_else(|| s.strip_prefix("0O")) {
        u32::from_str_radix(oct, 8).ok()
    } else {
        s.parse::<u32>().ok()
    }
}

fn at_address(device: &Device, addr: Node<'_, '_>) -> bool {
    let Some(bus) = addr.attribute("bus").and_then(parse_u32_auto) else {
        return false;
    };
    if bus != device.bus {
        return false;
    }
    if let Some(dev_attr) = addr.attribute("device") {
        return parse_u32_auto(dev_attr) == Some(device.address);
    }
    let port_suffix = device.port.split_once('-').map(|(_, r)| r).unwrap_or("");
    addr.attribute("port") == Some(port_suffix)
}

pub fn apply_assignment(
    devices: &mut [Device],
    missing: &mut Vec<Device>,
    owner: &str,
    guest_id: &str,
    node: Node<'_, '_>,
    full_xml: &str,
) {
    let Some(source) = node.children().find(|n| n.has_tag_name("source")) else {
        return;
    };
    let addr = source.children().find(|n| n.has_tag_name("address"));
    let vendor_node = source.children().find(|n| n.has_tag_name("vendor"));
    let product_node = source.children().find(|n| n.has_tag_name("product"));
    let ids = match (
        vendor_node
            .and_then(|n| n.attribute("id"))
            .and_then(parse_u32_auto),
        product_node
            .and_then(|n| n.attribute("id"))
            .and_then(parse_u32_auto),
    ) {
        (Some(v), Some(p)) => Some((format!("{v:04x}"), format!("{p:04x}"))),
        _ => None,
    };

    let mut matches: Vec<usize> = Vec::new();
    for (i, device) in devices.iter_mut().enumerate() {
        if let Some(a) = addr {
            if !at_address(device, a) {
                continue;
            }
        }
        let is_missing = source.attribute("missing") == Some("yes");
        let id_mismatch = ids
            .as_ref()
            .is_some_and(|(v, p)| v != &device.vendor || p != &device.product);
        if is_missing || id_mismatch {
            if addr.is_some() {
                device.blocked = format!("{owner} に以前の USB 割り当てが残っています");
            }
            continue;
        }
        matches.push(i);
    }

    let node_xml = full_xml[node.range()].to_string();
    let tag_name = node.tag_name().name();
    for &i in &matches {
        if matches.len() > 1 {
            devices[i].blocked = format!("{owner} の同型機器を特定できません");
        } else if owner != DOMAIN || tag_name == "interface" {
            devices[i].blocked = format!("{owner} が使用中です");
        } else {
            devices[i].attached = true;
            devices[i].xml = node_xml.clone();
            devices[i].guest_id = guest_id.to_string();
        }
    }

    if matches.is_empty() && owner == DOMAIN && tag_name == "hostdev" {
        if let Some(alias_name) = node
            .children()
            .find(|n| n.has_tag_name("alias"))
            .and_then(|n| n.attribute("name"))
        {
            let label = match &ids {
                Some((v, p)) => format!("{v}:{p} / {alias_name}"),
                None => alias_name.to_string(),
            };
            missing.push(Device {
                port: String::new(),
                bus: 0,
                address: 0,
                vendor: String::new(),
                product: String::new(),
                inode: 0,
                name: format!("取り外し済み USB（{label}）"),
                sensitive: false,
                blocked: String::new(),
                attached: true,
                xml: node_xml,
                guest_id: guest_id.to_string(),
            });
        }
    }
}

pub fn apply_domain_xml(
    devices: &mut [Device],
    missing: &mut Vec<Device>,
    owner: &str,
    xml: &str,
) -> Result<(), String> {
    let doc = Document::parse(xml)
        .map_err(|e| format!("USB 接続を確認または変更できません。{e}"))?;
    let root = doc.root_element();
    let guest_id = root.attribute("id").unwrap_or("");
    let Some(devs_node) = root.children().find(|n| n.has_tag_name("devices")) else {
        return Ok(());
    };

    for child in devs_node.children() {
        if child.has_tag_name("hostdev") && child.attribute("type") == Some("usb") {
            apply_assignment(devices, missing, owner, guest_id, child, xml);
        } else if child.has_tag_name("interface") && child.attribute("type") == Some("hostdev") {
            let is_usb = child
                .children()
                .find(|n| n.has_tag_name("source"))
                .is_some_and(|src| {
                    src.children().any(|c| {
                        (c.has_tag_name("address") && c.attribute("type") == Some("usb"))
                            || c.has_tag_name("vendor")
                    })
                });
            if is_usb {
                apply_assignment(devices, missing, owner, guest_id, child, xml);
            }
        }
    }
    Ok(())
}

fn inventory(conn: &Connection, paths: &SysPaths) -> Result<(Option<Domain>, Vec<Device>), String> {
    let mut devices = host_devices(paths)?;
    let mut missing = Vec::new();
    let mut target: Option<Domain> = None;

    let domains = conn
        .list_active_domains()
        .map_err(|e| format!("USB 接続を確認または変更できません。{e}"))?;
    for dom in domains {
        let owner = dom
            .name()
            .map_err(|e| format!("USB 接続を確認または変更できません。{e}"))?;
        let xml = dom
            .xml_desc(0)
            .map_err(|e| format!("USB 接続を確認または変更できません。{e}"))?;
        apply_domain_xml(&mut devices, &mut missing, &owner, &xml)?;
        if owner == DOMAIN {
            target = Some(dom);
        }
    }
    devices.extend(missing);
    Ok((target, devices))
}

pub fn snapshot() -> Result<(bool, Vec<Device>), String> {
    let conn = Connection::open_read_only(URI)
        .map_err(|e| format!("USB 接続を確認または変更できません。{e}"))?;
    let (target, devices) = inventory(&conn, &SysPaths::default())?;
    Ok((target.is_some(), devices))
}

pub fn build_attach_xml(current: &Device) -> String {
    let vendor_num = u32::from_str_radix(&current.vendor, 16).unwrap_or(0);
    if vendor_num != 0 {
        format!(
            "<hostdev mode=\"subsystem\" type=\"usb\"><source><vendor id=\"0x{}\" /><product id=\"0x{}\" /><address bus=\"{}\" device=\"{}\" /></source></hostdev>",
            current.vendor, current.product, current.bus, current.address
        )
    } else {
        format!(
            "<hostdev mode=\"subsystem\" type=\"usb\"><source><address bus=\"{}\" device=\"{}\" /></source></hostdev>",
            current.bus, current.address
        )
    }
}

pub fn extract_alias_from_xml(xml: &str) -> Result<String, String> {
    let doc = Document::parse(xml)
        .map_err(|e| format!("USB 接続を確認または変更できません。{e}"))?;
    doc.root_element()
        .children()
        .find(|n| n.has_tag_name("alias"))
        .and_then(|n| n.attribute("name"))
        .map(|s| s.to_string())
        .ok_or_else(|| "USB 割り当ての alias が見つかりません".to_string())
}

pub fn set_attached_direct(selected: &Device, wanted: bool) -> Result<(), String> {
    let conn = Connection::open(URI)
        .map_err(|e| format!("USB 接続を確認または変更できません。{e}"))?;
    let (target, devices) = inventory(&conn, &SysPaths::default())?;
    let Some(target) = target else {
        return Err("Windows 11 VM を先に起動してください".to_string());
    };
    let selected_id = selected.identity();
    let Some(current) = devices.iter().find(|d| d.identity() == selected_id) else {
        return Err("USB の接続状態が変わりました。一覧から選び直してください".to_string());
    };
    if !current.blocked.is_empty() {
        return Err(current.blocked.clone());
    }
    if current.attached == wanted {
        return Ok(());
    }
    if current.sensitive && !selected.sensitive {
        return Err("USB 機器の種類が変わりました。一覧から選び直してください".to_string());
    }

    if wanted {
        let xml = build_attach_xml(current);
        target
            .attach_device_flags(&xml, VIR_DOMAIN_AFFECT_LIVE)
            .map_err(|e| format!("USB 接続を確認または変更できません。{e}"))?;
    } else if (&current.guest_id, &current.xml) != (&selected.guest_id, &selected.xml) {
        return Err("Windows の USB 割り当てが変わりました。一覧から選び直してください".to_string());
    } else if current.missing() {
        let alias = extract_alias_from_xml(&current.xml)?;
        target
            .detach_device_alias(&alias, VIR_DOMAIN_AFFECT_LIVE)
            .map_err(|e| format!("USB 接続を確認または変更できません。{e}"))?;
    } else {
        target
            .detach_device_flags(&current.xml, VIR_DOMAIN_AFFECT_LIVE)
            .map_err(|e| format!("USB 接続を確認または変更できません。{e}"))?;
    }
    Ok(())
}

pub fn set_attached(selected: &Device, wanted: bool) -> Result<(), String> {
    if let Ok(helper) = env::var("WIN11_USB_HELPER") {
        if !helper.is_empty() {
            let payload = serde_json::to_string(&HelperRequest {
                device: selected.clone(),
                wanted,
            })
            .map_err(|e| format!("USB 接続を確認または変更できません。{e}"))?;

            let mut child = Command::new(SUDO)
                .args(["-n", &helper])
                .env("LC_ALL", "C")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| format!("USB 接続を確認または変更できません。{e}"))?;

            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(payload.as_bytes());
            }
            let output = child
                .wait_with_output()
                .map_err(|e| format!("USB 接続を確認または変更できません。{e}"))?;
            if output.status.success() {
                return Ok(());
            }
            let stderr = String::from_utf8_lossy(&output.stderr);
            if !stderr.trim_start().starts_with("sudo:") {
                let msg = stderr
                    .trim()
                    .lines()
                    .last()
                    .unwrap_or("USB 接続を変更できませんでした");
                return Err(msg.to_string());
            }
        }
    }
    set_attached_direct(selected, wanted)
}

pub fn parse_request(text: &str) -> Result<(Device, bool), String> {
    let req: HelperRequest =
        serde_json::from_str(text).map_err(|e| format!("invalid request: {e}"))?;
    Ok((req.device, req.wanted))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_device(port: &str, bus: u32, addr: u32, vendor: &str, product: &str) -> Device {
        Device {
            port: port.into(),
            bus,
            address: addr,
            vendor: vendor.into(),
            product: product.into(),
            inode: 100 + addr as u64,
            name: format!("Device {port}"),
            sensitive: false,
            blocked: String::new(),
            attached: false,
            xml: String::new(),
            guest_id: String::new(),
        }
    }

    #[test]
    fn parse_request_accepts_valid_and_rejects_extra_fields() {
        let dev = sample_device("1-2", 1, 5, "046d", "c52b");
        let json = serde_json::to_string(&HelperRequest {
            device: dev.clone(),
            wanted: true,
        })
        .unwrap();
        let (parsed, wanted) = parse_request(&json).unwrap();
        assert_eq!(parsed, dev);
        assert!(wanted);

        assert!(parse_request(r#"{"device":{},"wanted":true,"extra":1}"#).is_err());
        assert!(parse_request(r#"{"wanted":true}"#).is_err());
    }

    #[test]
    fn build_attach_xml_omits_zero_vendor() {
        let normal = sample_device("1-2", 1, 5, "046d", "c52b");
        let xml = build_attach_xml(&normal);
        assert!(xml.contains(r#"vendor id="0x046d""#));
        assert!(xml.contains(r#"product id="0xc52b""#));
        assert!(xml.contains(r#"address bus="1" device="5""#));

        let zero_vendor = sample_device("1-3", 2, 7, "0000", "0001");
        let xml2 = build_attach_xml(&zero_vendor);
        assert!(!xml2.contains("vendor"));
        assert!(xml2.contains(r#"address bus="2" device="7""#));
    }

    #[test]
    fn apply_domain_xml_matches_exact_address_and_detects_missing() {
        let mut devices = vec![
            sample_device("1-2", 1, 5, "046d", "c52b"),
            sample_device("1-3", 1, 6, "046d", "c52b"),
        ];
        let mut missing = Vec::new();
        let xml = r#"<domain id="3"><devices>
            <hostdev mode="subsystem" type="usb">
                <source><vendor id="0x046d"/><product id="0xc52b"/><address bus="1" device="5"/></source>
                <alias name="hostdev0"/>
            </hostdev>
            <hostdev mode="subsystem" type="usb">
                <source><vendor id="0x1234"/><product id="0x5678"/><address bus="2" device="9"/></source>
                <alias name="hostdev1"/>
            </hostdev>
        </devices></domain>"#;

        apply_domain_xml(&mut devices, &mut missing, DOMAIN, xml).unwrap();
        assert!(devices[0].attached);
        assert_eq!(devices[0].guest_id, "3");
        assert!(devices[0].xml.contains("hostdev0"));
        assert!(!devices[1].attached);

        assert_eq!(missing.len(), 1);
        assert!(missing[0].missing());
        assert!(missing[0].name.contains("1234:5678 / hostdev1"));
        assert_eq!(extract_alias_from_xml(&missing[0].xml).unwrap(), "hostdev1");
    }

    #[test]
    fn duplicate_without_address_is_blocked() {
        let mut devices = vec![
            sample_device("1-2", 1, 5, "046d", "c52b"),
            sample_device("1-3", 1, 6, "046d", "c52b"),
        ];
        let mut missing = Vec::new();
        let xml = r#"<domain id="3"><devices>
            <hostdev mode="subsystem" type="usb">
                <source><vendor id="0x046d"/><product id="0xc52b"/></source>
            </hostdev>
        </devices></domain>"#;
        apply_domain_xml(&mut devices, &mut missing, DOMAIN, xml).unwrap();
        assert!(devices[0].blocked.contains("同型機器を特定できません"));
        assert!(devices[1].blocked.contains("同型機器を特定できません"));
    }

    #[test]
    fn other_domain_blocks_device() {
        let mut devices = vec![sample_device("1-2", 1, 5, "046d", "c52b")];
        let mut missing = Vec::new();
        let xml = r#"<domain id="9"><devices>
            <hostdev mode="subsystem" type="usb">
                <source><vendor id="0x046d"/><product id="0xc52b"/><address bus="1" device="5"/></source>
            </hostdev>
        </devices></domain>"#;
        apply_domain_xml(&mut devices, &mut missing, "ubuntu", xml).unwrap();
        assert!(!devices[0].attached);
        assert_eq!(devices[0].blocked, "ubuntu が使用中です");
    }

    fn make_sys_usb_device(
        root: &Path,
        usb_root: &Path,
        port: &str,
        address: u32,
        device_class: &str,
        interface_class: &str,
        product: &str,
    ) -> PathBuf {
        let node = root.join("devices/usb1").join(port);
        let iface = node.join(format!("{port}:1.0"));
        fs::create_dir_all(&iface).unwrap();
        std::os::unix::fs::symlink(&node, usb_root.join(port)).unwrap();
        std::os::unix::fs::symlink(&iface, usb_root.join(format!("{port}:1.0"))).unwrap();
        for (k, v) in [
            ("idVendor", "045e"),
            ("idProduct", product),
            ("product", "Same model"),
            ("bDeviceClass", device_class),
            ("busnum", "1"),
            ("devnum", &address.to_string()),
        ] {
            fs::write(node.join(k), format!("{v}\n")).unwrap();
        }
        fs::write(iface.join("bInterfaceClass"), format!("{interface_class}\n")).unwrap();
        node
    }

    #[test]
    fn hubs_and_interfaces_are_not_selectable_and_duplicates_differentiated() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path();
        let usb_root = root.join("bus/usb/devices");
        let block_root = root.join("class/block");
        fs::create_dir_all(&usb_root).unwrap();
        fs::create_dir_all(&block_root).unwrap();
        let mountinfo = root.join("mountinfo");
        fs::write(&mountinfo, "").unwrap();
        let swaps = root.join("swaps");
        fs::write(&swaps, "Filename\tType\tSize\tUsed\tPriority\n").unwrap();
        let paths = SysPaths {
            usb_root: usb_root.clone(),
            block_root,
            btrfs_root: root.join("fs/btrfs"),
            mountinfo,
            swaps,
        };

        make_sys_usb_device(root, &usb_root, "usb1", 1, "09", "09", "1234");
        make_sys_usb_device(root, &usb_root, "1-1", 2, "09", "09", "1234");
        make_sys_usb_device(root, &usb_root, "1-2", 11, "00", "ff", "1234");
        make_sys_usb_device(root, &usb_root, "1-3", 12, "00", "ff", "1234");

        let devices = host_devices(&paths).unwrap();
        let ports: Vec<_> = devices.iter().map(|d| d.port.as_str()).collect();
        assert_eq!(ports, vec!["1-2", "1-3"]);
        assert_ne!(devices[0].identity(), devices[1].identity());
    }

    #[test]
    fn mounted_or_held_partition_blocks_whole_composite_usb_device() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path();
        let usb_root = root.join("bus/usb/devices");
        let block_root = root.join("class/block");
        fs::create_dir_all(&usb_root).unwrap();
        fs::create_dir_all(&block_root).unwrap();
        let mountinfo = root.join("mountinfo");
        fs::write(&mountinfo, "").unwrap();
        let swaps = root.join("swaps");
        fs::write(&swaps, "Filename\tType\tSize\tUsed\tPriority\n").unwrap();
        let paths = SysPaths {
            usb_root: usb_root.clone(),
            block_root: block_root.clone(),
            btrfs_root: root.join("fs/btrfs"),
            mountinfo: mountinfo.clone(),
            swaps,
        };

        let node = make_sys_usb_device(root, &usb_root, "1-2", 11, "00", "08", "1234");
        let disk = node.join("1-2:1.0/host1/target1:0:0/1:0:0:0/block/sdb");
        let part = disk.join("sdb1");
        fs::create_dir_all(&part).unwrap();
        fs::write(part.join("partition"), "1\n").unwrap();
        for (dir, dev) in [(&disk, "8:16"), (&part, "8:17")] {
            fs::write(dir.join("dev"), format!("{dev}\n")).unwrap();
            fs::create_dir_all(dir.join("holders")).unwrap();
            std::os::unix::fs::symlink(dir, block_root.join(dir.file_name().unwrap())).unwrap();
        }

        let initial = host_devices(&paths).unwrap();
        assert_eq!(initial.len(), 1);
        assert!(initial[0].sensitive);
        assert!(initial[0].blocked.is_empty());

        fs::write(
            &mountinfo,
            "72 24 8:17 / /media/disk rw - ext4 /dev/sdb1 rw\n",
        )
        .unwrap();
        let mounted = host_devices(&paths).unwrap();
        assert!(!mounted[0].blocked.is_empty());

        fs::write(&mountinfo, "").unwrap();
        fs::create_dir_all(part.join("holders/md127")).unwrap();
        let held = host_devices(&paths).unwrap();
        assert!(!held[0].blocked.is_empty());

        fs::remove_file(&mountinfo).unwrap();
        assert!(host_devices(&paths).is_err());
        fs::write(&mountinfo, "").unwrap();
        fs::remove_dir_all(part.join("holders")).unwrap();
        assert!(host_devices(&paths).is_err());

    }

    #[test]
    fn replug_and_missing_address_change_invalidate_identity() {
        let d1 = sample_device("1-2", 1, 11, "045e", "1234");
        let mut d2 = d1.clone();
        d2.address = 12;
        assert_ne!(d1.identity(), d2.identity());

        let m1 = Device {
            port: String::new(),
            bus: 0,
            address: 0,
            vendor: String::new(),
            product: String::new(),
            inode: 0,
            name: "removed".into(),
            sensitive: false,
            blocked: String::new(),
            attached: true,
            xml: "<hostdev><source><address bus='1' device='11'/></source><alias name='hostdev3'/></hostdev>".into(),
            guest_id: "3".into(),
        };
        let mut m2 = m1.clone();
        m2.xml = m2.xml.replace("device='11'", "device='12'");
        assert_ne!(m1.identity(), m2.identity());
    }
}
