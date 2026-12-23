//! Windows 11 VM (win11) lifecycle, VFIO guard, Looking Glass launcher,
//! Stable Diffusion handoff, hook upgrader, and preparation tooling.

pub mod gpu_lifecycle;
pub mod hook_upgrade;
pub mod looking_glass;
pub mod prepare;
pub mod sd_handoff;
pub mod vfio_guard;

use sha2::{Digest, Sha256};
use std::path::Path;
use std::process::Command;
use std::{fs, io};

pub const DOMAIN: &str = "win11";
pub const UUID: &str = "62d7971a-cb77-4a47-9386-c6b1e4d3a3fb";
pub const GPU: &str = "0000:0b:00.0";
pub const AUDIO: &str = "0000:0b:00.1";
pub const HOST_GPU: &str = "0000:06:00.0";
pub const LACT_GPU_ID: &str = "1002:747E-1849:5324-0000:0b:00.0";
pub const DEFAULT_BASE_DIR: &str = "/home/takeshi/vms/Windows11";
pub const DISK_SRC: &str = "/home/takeshi/vms/Windows11/Windows11.qcow2";
pub const NVRAM_PATH: &str = "/var/lib/libvirt/qemu/nvram/win11_VARS.fd";
pub const SUDO_BIN: &str = "/run/wrappers/bin/sudo";

pub fn parse_int_auto(s: &str) -> Option<u32> {
    let s = s.trim();
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).ok()
    } else if let Some(oct) = s.strip_prefix("0o").or_else(|| s.strip_prefix("0O")) {
        u32::from_str_radix(oct, 8).ok()
    } else {
        s.parse::<u32>().ok()
    }
}

pub fn sha256_bytes(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub fn run_virt_xml_validate(path: &Path, timeout_secs: u32) -> Result<(), String> {
    let output = timed_command("virt-xml-validate", timeout_secs)
        .arg(path)
        .arg("domain")
        .output()
        .map_err(|e| format!("virt-xml-validate の実行に失敗: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "virt-xml-validate failed for {}: {}",
            path.display(),
            stderr.trim()
        ));
    }
    Ok(())
}

pub fn run_virsh_readonly(args: &[&str], timeout_secs: u32) -> Result<String, String> {
    let mut cmd = timed_command("virsh", timeout_secs);
    cmd.args(["--readonly", "-c", "qemu:///system"]);
    cmd.args(args);
    cmd.env("LC_ALL", "C");
    let output = cmd
        .output()
        .map_err(|e| format!("virsh の実行に失敗: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "virsh {} failed: {}",
            args.join(" "),
            stderr.trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Bound helper execution while a libvirt hook holds the GPU lock.
pub(crate) fn timed_command(program: &str, seconds: u32) -> Command {
    let mut command = Command::new("timeout");
    command
        .args(["--verbose", "--kill-after=1s"])
        .arg(seconds.to_string())
        .arg(program);
    command
}

pub(crate) fn optional_sysfs<T>(result: io::Result<T>) -> Result<Option<T>, String> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(e.to_string()),
    }
}

pub(crate) fn parse_major_minor(text: &str) -> Option<u64> {
    let (maj, min) = text.trim().split_once(':')?;
    let maj = maj.parse::<u32>().ok()?;
    let min = min.parse::<u32>().ok()?;
    Some(libc::makedev(maj, min))
}

/// A missing sysfs driver link means unbound. A broken or unreadable link is ambiguous.
pub(crate) fn pci_driver(device: &Path) -> Result<Option<String>, String> {
    let link = device.join("driver");
    match fs::symlink_metadata(&link) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{} を確認できません: {e}", link.display())),
        Ok(meta) if !meta.file_type().is_symlink() => {
            return Err(format!(
                "{} はドライバーへのリンクではありません",
                link.display()
            ));
        }
        Ok(_) => {}
    }
    let driver =
        fs::canonicalize(&link).map_err(|e| format!("{} を解決できません: {e}", link.display()))?;
    let name = driver
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("{} のドライバー名が不正です", link.display()))?;
    Ok(Some(name.to_string()))
}
