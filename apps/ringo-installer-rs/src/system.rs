//! Hardware discovery, disk safety filtering, network helpers, and NixOS install execution.

use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::model::{BootMode, DiskInfo, InstallAnswers, KeyboardLayout, SpModeChoice};
use crate::sp_presets::{render_install_json, render_sp_mode_overrides_json};

pub fn detect_boot_mode() -> BootMode {
    if Path::new("/sys/firmware/efi").exists() {
        BootMode::Uefi
    } else {
        BootMode::Bios
    }
}

/// Detects the primary PCI display controller vendor for a helpful SP Mode hint.
pub fn detect_gpu_hint() -> Option<String> {
    let entries = fs::read_dir("/sys/bus/pci/devices").ok()?;
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        let class = fs::read_to_string(p.join("class")).unwrap_or_default();
        if !class.trim().starts_with("0x03") {
            continue;
        }
        let vendor = fs::read_to_string(p.join("vendor")).unwrap_or_default();
        let label = match vendor.trim() {
            "0x10de" => "NVIDIA",
            "0x1002" => "AMD Radeon",
            "0x8086" => "Intel Graphics",
            _ => continue,
        };
        if !found.contains(&label) {
            found.push(label);
        }
    }
    if found.is_empty() {
        None
    } else {
        Some(found.join(" + "))
    }
}

/// Lists all valid IANA timezones from `/etc/zoneinfo` or `/usr/share/zoneinfo`.
pub fn list_all_timezones() -> Vec<String> {
    let roots = [
        Path::new("/etc/zoneinfo"),
        Path::new("/usr/share/zoneinfo"),
    ];
    let root = match roots.iter().find(|p| p.is_dir()) {
        Some(p) => *p,
        None => return vec!["Asia/Tokyo".into(), "UTC".into(), "America/New_York".into()],
    };
    let mut out = Vec::new();
    collect_zones(root, root, &mut out);
    out.sort();
    out.dedup();
    out
}

fn collect_zones(base: &Path, cur: &Path, out: &mut Vec<String>) {
    let Ok(rd) = fs::read_dir(cur) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if matches!(
            name_str.as_ref(),
            "posix" | "right" | "Etc" | "posixrules" | "leap-seconds.list" | "leapseconds"
        ) || name_str.ends_with(".tab")
            || name_str.ends_with(".zi")
        {
            continue;
        }
        if path.is_dir() {
            collect_zones(base, &path, out);
        } else if path.is_file() {
            if let Ok(rel) = path.strip_prefix(base) {
                let s = rel.to_string_lossy().to_string();
                if s.contains('/') || s == "UTC" {
                    out.push(s);
                }
            }
        }
    }
}

/// Applies console keymap immediately when running on a Linux VT.
pub fn apply_console_keymap(kb: KeyboardLayout) {
    let _ = Command::new("loadkeys")
        .arg(kb.console_keymap())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Returns true only for live installation media volume labels (never installed `RINGO_ROOT` / `RINGO_EFI`).
fn is_live_media_label(label: &str) -> bool {
    let upper = label.to_ascii_uppercase();
    upper == "RINGO_INSTALLER"
        || upper.starts_with("RINGO_INSTALLER_")
        || upper.starts_with("RINGO_ISO")
        || upper.starts_with("NIXOS_ISO")
        || upper.starts_with("NIXOS_MINIMAL")
        || upper.starts_with("NIXOS_GRAPHICAL")
        || upper.starts_with("NIXOS_LIVE")
}

/// Resolves the block device name(s) backing the live ISO media so they are never offered as install targets.
fn detect_boot_medium_disks() -> BTreeSet<String> {
    let mut protected = BTreeSet::new();
    for mp in ["/iso", "/nix/.ro-store", "/mnt-root", "/run/archiso/bootmnt"] {
        if let Ok(out) = Command::new("findmnt")
            .args(["-no", "SOURCE", mp])
            .output()
        {
            if out.status.success() {
                let src = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if src.starts_with("/dev/") {
                    protected.insert(src.clone());
                    if let Ok(pk) = Command::new("lsblk")
                        .args(["-no", "PKNAME", &src])
                        .output()
                    {
                        for line in String::from_utf8_lossy(&pk.stdout).lines() {
                            let l = line.trim();
                            if !l.is_empty() {
                                protected.insert(format!("/dev/{l}"));
                            }
                        }
                    }
                }
            }
        }
    }
    if let Ok(rd) = fs::read_dir("/dev/disk/by-label") {
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if is_live_media_label(&name) {
                if let Ok(target) = fs::canonicalize(entry.path()) {
                    let s = target.to_string_lossy().to_string();
                    protected.insert(s.clone());
                    if let Ok(pk) = Command::new("lsblk").args(["-no", "PKNAME", &s]).output() {
                        for line in String::from_utf8_lossy(&pk.stdout).lines() {
                            let l = line.trim();
                            if !l.is_empty() {
                                protected.insert(format!("/dev/{l}"));
                            }
                        }
                    }
                }
            }
        }
    }
    protected
}

/// Parses `lsblk -P -b -d -o NAME,SIZE,MODEL,TRAN,TYPE,RM,RO` safely without external JSON crates.
pub fn parse_lsblk_pairs(output: &str, protected: &BTreeSet<String>) -> Vec<DiskInfo> {
    let mut disks = Vec::new();
    for line in output.lines() {
        let mut name = String::new();
        let mut size_bytes = 0u64;
        let mut model = String::new();
        let mut transport = String::new();
        let mut dev_type = String::new();
        let mut removable = false;
        let mut read_only = false;

        let mut rest = line.trim();
        while !rest.is_empty() {
            let Some(eq) = rest.find('=') else {
                break;
            };
            let key = rest[..eq].trim();
            rest = &rest[eq + 1..];
            let val = if let Some(after_q) = rest.strip_prefix('"') {
                let mut v = String::new();
                let mut chars = after_q.chars();
                let mut consumed = 1;
                while let Some(c) = chars.next() {
                    consumed += c.len_utf8();
                    if c == '\\' {
                        if let Some(esc) = chars.next() {
                            consumed += esc.len_utf8();
                            v.push(esc);
                        }
                    } else if c == '"' {
                        break;
                    } else {
                        v.push(c);
                    }
                }
                rest = rest[consumed..].trim_start();
                v
            } else {
                let end = rest.find(' ').unwrap_or(rest.len());
                let v = rest[..end].to_string();
                rest = rest[end..].trim_start();
                v
            };

            match key {
                "NAME" => name = val,
                "SIZE" => size_bytes = val.parse::<u64>().unwrap_or(0),
                "MODEL" => model = val.trim().to_string(),
                "TRAN" => transport = val.trim().to_string(),
                "TYPE" => dev_type = val,
                "RM" => removable = val == "1" || val.eq_ignore_ascii_case("true"),
                "RO" => read_only = val == "1" || val.eq_ignore_ascii_case("true"),
                _ => {}
            }
        }

        if dev_type != "disk" || read_only || size_bytes < 4 * 1024 * 1024 * 1024 {
            continue;
        }
        if name.starts_with("loop")
            || name.starts_with("ram")
            || name.starts_with("zram")
            || name.starts_with("sr")
            || name.starts_with("fd")
        {
            continue;
        }
        let path = format!("/dev/{name}");
        if protected.contains(&path) {
            continue;
        }
        disks.push(DiskInfo {
            path,
            size_bytes,
            model,
            transport,
            removable,
        });
    }
    disks
}

pub fn discover_disks(dry_run: bool) -> Vec<DiskInfo> {
    if dry_run {
        return vec![
            DiskInfo {
                path: "/dev/nvme0n1".into(),
                size_bytes: 512 * 1024 * 1024 * 1024,
                model: "DryRun NVMe SSD 512GB".into(),
                transport: "nvme".into(),
                removable: false,
            },
            DiskInfo {
                path: "/dev/sda".into(),
                size_bytes: 256 * 1024 * 1024 * 1024,
                model: "DryRun SATA SSD 256GB".into(),
                transport: "sata".into(),
                removable: false,
            },
        ];
    }
    let protected = detect_boot_medium_disks();
    let Ok(out) = Command::new("lsblk")
        .args(["-P", "-b", "-d", "-o", "NAME,SIZE,MODEL,TRAN,TYPE,RM,RO"])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    parse_lsblk_pairs(&String::from_utf8_lossy(&out.stdout), &protected)
}

pub fn check_internet() -> bool {
    Command::new("curl")
        .args([
            "--head",
            "--silent",
            "--fail",
            "--connect-timeout",
            "3",
            "--max-time",
            "5",
            "https://cache.nixos.org/nix-cache-info",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

pub fn scan_wifi_ssids() -> Vec<(String, String)> {
    let _ = Command::new("nmcli")
        .args(["device", "wifi", "rescan"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let Ok(out) = Command::new("nmcli")
        .args(["-t", "-f", "SSID,SIGNAL,SECURITY", "device", "wifi", "list"])
        .output()
    else {
        return Vec::new();
    };
    let mut seen = BTreeSet::new();
    let mut list = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let parts: Vec<&str> = line.split(':').collect();
        if parts.len() >= 3 {
            let ssid = parts[0].trim();
            if ssid.is_empty() || !seen.insert(ssid.to_string()) {
                continue;
            }
            let detail = format!("Signal {}%  {}", parts[1], parts[2]);
            list.push((ssid.to_string(), detail));
        }
    }
    list
}

pub fn connect_wifi(ssid: &str, password: &str) -> Result<(), String> {
    let mut cmd = Command::new("nmcli");
    cmd.args(["device", "wifi", "connect", ssid]);
    if !password.is_empty() {
        cmd.args(["password", password]);
    }
    let out = cmd.output().map_err(|e| format!("nmcli error: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

fn partition_path(disk: &str, num: u32) -> String {
    if disk
        .chars()
        .last()
        .map(|c| c.is_ascii_digit())
        .unwrap_or(false)
    {
        format!("{disk}p{num}")
    } else {
        format!("{disk}{num}")
    }
}

fn run_cmd(program: &str, args: &[&str]) -> Result<(), String> {
    let status = Command::new(program)
        .args(args)
        .status()
        .map_err(|e| format!("Failed to execute {program}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "Command `{program} {}` failed with status {status}",
            args.join(" ")
        ))
    }
}

fn hash_password(password: &str) -> Result<String, String> {
    let mut child = Command::new("mkpasswd")
        .args(["-m", "yescrypt", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Failed to launch mkpasswd: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(password.as_bytes())
            .and_then(|_| stdin.write_all(b"\n"))
            .map_err(|e| format!("Failed to pipe password to mkpasswd: {e}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("mkpasswd failed: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "mkpasswd error: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Copies live-session NetworkManager profiles (e.g. Wi-Fi connected during install)
/// into `/mnt/etc/NetworkManager/system-connections` with strict `0600` permissions.
fn copy_live_nm_connections() {
    use std::os::unix::fs::PermissionsExt;

    let src_dir = Path::new("/etc/NetworkManager/system-connections");
    let Ok(entries) = fs::read_dir(src_dir) else {
        return;
    };
    let dst_dir = Path::new("/mnt/etc/NetworkManager/system-connections");
    let mut created_dir = false;
    for entry in entries.flatten() {
        let src_path = entry.path();
        if !src_path.is_file() {
            continue;
        }
        let Some(name) = src_path.file_name() else {
            continue;
        };
        if !created_dir {
            if fs::create_dir_all(dst_dir).is_err() {
                return;
            }
            let _ = fs::set_permissions(dst_dir, fs::Permissions::from_mode(0o755));
            created_dir = true;
        }
        let dst_path = dst_dir.join(name);
        if fs::copy(&src_path, &dst_path).is_ok() {
            let _ = fs::set_permissions(&dst_path, fs::Permissions::from_mode(0o600));
        }
    }
}

fn set_target_password(user: &str, password: &str) -> Result<(), String> {
    let hash = hash_password(password)?;
    let mut child = Command::new("nixos-enter")
        .args(["--root", "/mnt", "--", "chpasswd", "-e"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Failed to run nixos-enter chpasswd: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        writeln!(stdin, "{user}:{hash}")
            .map_err(|e| format!("Failed to feed chpasswd: {e}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("chpasswd failed: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "chpasswd failed for {user}: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(())
}

/// Selects the NixOS flake configuration target for installation:
/// - `defer_sp_online_install == true`: `#ringo-8gb` (ignores the SP-enabled overridesFile so offline install succeeds).
/// - `SpModeChoice::None`: `#ringo` (applies the clean generic `sp-mode-overrides.json` offline so `/etc/ringo/sp-mode-active.json` matches on first boot).
/// - `SpModeChoice::{Intel,Amd,Nvidia}` online: `#ringo-sp`.
fn select_install_config_name(sp_mode: SpModeChoice, defer_sp_online_install: bool) -> &'static str {
    if defer_sp_online_install {
        "ringo-8gb"
    } else if sp_mode == SpModeChoice::None {
        "ringo"
    } else {
        "ringo-sp"
    }
}

/// Executes installation (or stages generated JSON configs in `/tmp/ringo-installer-dry-run` on dry run).
pub fn execute_install(
    answers: &InstallAnswers,
    flake_src: &Path,
    dry_run: bool,
    mut on_progress: impl FnMut(usize, usize, &str),
) -> Result<PathBuf, String> {
    let total_steps = 7;
    let disk = answers
        .target_disk
        .as_ref()
        .ok_or_else(|| "No target disk selected".to_string())?;

    let install_json = render_install_json(answers);
    let sp_json = render_sp_mode_overrides_json(answers.sp_mode);

    if dry_run {
        let stage = PathBuf::from("/tmp/ringo-installer-dry-run");
        fs::create_dir_all(&stage).map_err(|e| format!("create dry-run dir: {e}"))?;
        on_progress(1, total_steps, "Dry-run: writing ringo-install.json");
        fs::write(stage.join("ringo-install.json"), &install_json)
            .map_err(|e| format!("write ringo-install.json: {e}"))?;
        on_progress(2, total_steps, "Dry-run: writing sp-mode-overrides.json");
        fs::write(stage.join("sp-mode-overrides.json"), &sp_json)
            .map_err(|e| format!("write sp-mode-overrides.json: {e}"))?;
        on_progress(7, total_steps, "Dry-run complete (no disks modified)");
        return Ok(stage);
    }

    // Step 1: Unmount stale targets & partition disk
    on_progress(1, total_steps, &format!("Partitioning {} ...", disk.path));
    let _ = Command::new("umount").args(["-R", "/mnt"]).status();
    let _ = Command::new("swapoff").arg("-a").status();
    let _ = Command::new("wipefs").args(["-af", &disk.path]).status();

    let (efi_part, root_part) = match answers.boot_mode {
        BootMode::Uefi => {
            run_cmd("parted", &["-s", &disk.path, "mklabel", "gpt"])?;
            run_cmd(
                "parted",
                &["-s", &disk.path, "mkpart", "ESP", "fat32", "1MiB", "513MiB"],
            )?;
            run_cmd("parted", &["-s", &disk.path, "set", "1", "esp", "on"])?;
            run_cmd(
                "parted",
                &["-s", &disk.path, "mkpart", "RINGO_ROOT", "ext4", "513MiB", "100%"],
            )?;
            (Some(partition_path(&disk.path, 1)), partition_path(&disk.path, 2))
        }
        BootMode::Bios => {
            run_cmd("parted", &["-s", &disk.path, "mklabel", "msdos"])?;
            run_cmd(
                "parted",
                &["-s", &disk.path, "mkpart", "primary", "ext4", "1MiB", "100%"],
            )?;
            run_cmd("parted", &["-s", &disk.path, "set", "1", "boot", "on"])?;
            (None, partition_path(&disk.path, 1))
        }
    };
    let _ = Command::new("udevadm").arg("settle").status();

    // Step 2: Format and mount partitions
    on_progress(2, total_steps, "Formatting and mounting filesystems ...");
    if let Some(ref efi) = efi_part {
        run_cmd("mkfs.fat", &["-F", "32", "-n", "RINGO_EFI", efi])?;
    }
    run_cmd("mkfs.ext4", &["-F", "-L", "RINGO_ROOT", &root_part])?;
    let _ = Command::new("udevadm").arg("settle").status();
    let _ = Command::new("modprobe").arg("ext4").status();
    let _ = Command::new("modprobe").arg("vfat").status();
    fs::create_dir_all("/mnt").map_err(|e| format!("mkdir /mnt: {e}"))?;
    if run_cmd("mount", &["-t", "ext4", &root_part, "/mnt"]).is_err() {
        std::thread::sleep(std::time::Duration::from_secs(2));
        run_cmd("mount", &["-t", "ext4", &root_part, "/mnt"])?;
    }
    if let Some(ref efi) = efi_part {
        fs::create_dir_all("/mnt/boot").map_err(|e| format!("mkdir /mnt/boot: {e}"))?;
        run_cmd("mount", &["-t", "vfat", "-o", "umask=0077", efi, "/mnt/boot"])?;
    }

    // Step 3: Copy Ringo flake source into /mnt/etc/nixos (preserve +x bits so Nix NAR hashes match ISO store!)
    on_progress(3, total_steps, "Copying Ringo OS configuration to /mnt/etc/nixos ...");
    let target_nixos = Path::new("/mnt/etc/nixos");
    fs::create_dir_all(target_nixos).map_err(|e| format!("mkdir /mnt/etc/nixos: {e}"))?;
    run_cmd(
        "cp",
        &[
            "-a",
            "--no-preserve=ownership",
            &format!("{}/.", flake_src.display()),
            "/mnt/etc/nixos",
        ],
    )?;
    run_cmd("chmod", &["-R", "u+w", "/mnt/etc/nixos"])?;

    // Step 4: Generate hardware-configuration.nix and write installer configs
    on_progress(
        4,
        total_steps,
        "Generating hardware-configuration.nix & applying answers ...",
    );
    let hw_out = Command::new("nixos-generate-config")
        .args(["--root", "/mnt", "--show-hardware-config"])
        .output()
        .map_err(|e| format!("nixos-generate-config failed: {e}"))?;
    if !hw_out.status.success() {
        return Err(format!(
            "nixos-generate-config failed: {}",
            String::from_utf8_lossy(&hw_out.stderr)
        ));
    }
    fs::write(target_nixos.join("hardware-configuration.nix"), &hw_out.stdout)
        .map_err(|e| format!("write hardware-configuration.nix: {e}"))?;
    fs::write(target_nixos.join("ringo-install.json"), &install_json)
        .map_err(|e| format!("write ringo-install.json: {e}"))?;
    fs::write(target_nixos.join("sp-mode-overrides.json"), &sp_json)
        .map_err(|e| format!("write sp-mode-overrides.json: {e}"))?;

    // Step 5: Build target system using ISO's pre-seeded flake inputs & store, then nixos-install --system
    // SP=None uses `#ringo` (100% same offline closure as `#ringo-8gb`, while keeping `/etc/ringo/sp-mode-active.json`
    // aligned with the clean `/etc/nixos/sp-mode-overrides.json`); deferred online SP uses `#ringo-8gb`; online SP uses `#ringo-sp`.
    let config_name = select_install_config_name(answers.sp_mode, answers.defer_sp_online_install);
    let offline_mode = answers.sp_mode == SpModeChoice::None || answers.defer_sp_online_install;
    let target_attr = format!("/mnt/etc/nixos#nixosConfigurations.{config_name}.config.system.build.toplevel");
    on_progress(
        5,
        total_steps,
        &format!("Building & installing Ringo OS (#{config_name}) — this may take several minutes ..."),
    );

    let mut override_args: Vec<String> = Vec::new();
    if let Ok(env_text) = fs::read_to_string("/etc/ringo-installer/flake-inputs.env") {
        for line in env_text.lines() {
            if let Some((k, v)) = line.split_once('=') {
                let path = v.trim();
                if path.is_empty() || !Path::new(path).exists() {
                    continue;
                }
                let input_name = match k.trim() {
                    "NIXPKGS_PATH" => Some("nixpkgs"),
                    "HOME_MANAGER_PATH" => Some("home-manager"),
                    "NIX_FLATPAK_PATH" => Some("nix-flatpak"),
                    _ => None,
                };
                if let Some(name) = input_name {
                    override_args.push("--override-input".to_string());
                    override_args.push(name.to_string());
                    override_args.push(format!("path:{path}"));
                }
            }
        }
    }

    let mut build_cmd = Command::new("nix");
    build_cmd.args([
        "build",
        "--no-link",
        "--no-update-lock-file",
        "--print-out-paths",
    ]);
    if offline_mode {
        build_cmd.arg("--offline");
    }
    for arg in &override_args {
        build_cmd.arg(arg);
    }
    build_cmd.arg(&target_attr);
    build_cmd.stdout(Stdio::piped());
    build_cmd.stderr(Stdio::inherit());

    let build_out = build_cmd
        .output()
        .map_err(|e| format!("Failed to start nix build: {e}"))?;
    if !build_out.status.success() {
        return Err(format!("nix build failed with status {}", build_out.status));
    }
    let built_system = String::from_utf8_lossy(&build_out.stdout)
        .lines()
        .last()
        .unwrap_or("")
        .trim()
        .to_string();
    if built_system.is_empty() || !Path::new(&built_system).exists() {
        return Err(format!("Built system path not found: '{built_system}'"));
    }

    let mut install_cmd = Command::new("nixos-install");
    install_cmd.args([
        "--root",
        "/mnt",
        "--no-root-passwd",
        "--system",
        &built_system,
    ]);
    if offline_mode {
        install_cmd.args(["--option", "substituters", ""]);
    }
    let status = install_cmd
        .status()
        .map_err(|e| format!("Failed to start nixos-install: {e}"))?;
    if !status.success() {
        return Err(format!("nixos-install failed with status {status}"));
    }

    // Step 6: Set user and administrator passwords securely into target /etc/shadow
    on_progress(6, total_steps, "Setting account passwords & network profiles ...");
    copy_live_nm_connections();
    if answers.user_is_admin {
        set_target_password(&answers.user_name, &answers.admin_password)?;
    } else {
        set_target_password(&answers.user_name, &answers.user_password)?;
        let admin = answers.effective_admin_name();
        set_target_password(admin, &answers.admin_password)?;
    }

    // Step 7: Sync and unmount cleanly
    on_progress(7, total_steps, "Syncing disks and unmounting /mnt ...");
    let _ = Command::new("sync").status();
    let _ = Command::new("umount").args(["-R", "/mnt"]).status();

    Ok(PathBuf::from("/mnt/etc/nixos"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lsblk_parser_filters_protected_and_loop_devices() {
        let sample = r#"
NAME="loop0" SIZE="4294967296" MODEL="" TRAN="" TYPE="loop" RM="0" RO="1"
NAME="sda" SIZE="15931539456" MODEL="USB Flash Drive" TRAN="usb" TYPE="disk" RM="1" RO="0"
NAME="nvme0n1" SIZE="512110190592" MODEL="Samsung SSD 980" TRAN="nvme" TYPE="disk" RM="0" RO="0"
NAME="vda" SIZE="68719476736" MODEL="QEMU HARDDISK" TRAN="virtio" TYPE="disk" RM="0" RO="0"
"#;
        let mut protected = BTreeSet::new();
        protected.insert("/dev/sda".to_string());
        let disks = parse_lsblk_pairs(sample, &protected);
        assert_eq!(disks.len(), 2);
        assert_eq!(disks[0].path, "/dev/nvme0n1");
        assert_eq!(disks[0].model, "Samsung SSD 980");
        assert_eq!(disks[1].path, "/dev/vda");
    }

    #[test]
    fn partition_path_handles_nvme_and_sata() {
        assert_eq!(partition_path("/dev/nvme0n1", 1), "/dev/nvme0n1p1");
        assert_eq!(partition_path("/dev/mmcblk0", 2), "/dev/mmcblk0p2");
        assert_eq!(partition_path("/dev/sda", 1), "/dev/sda1");
        assert_eq!(partition_path("/dev/vda", 2), "/dev/vda2");
    }

    #[test]
    fn live_media_label_excludes_installed_ringo_partitions() {
        assert!(is_live_media_label("RINGO_INSTALLER"));
        assert!(is_live_media_label("ringo_installer"));
        assert!(is_live_media_label("NIXOS_ISO"));
        assert!(is_live_media_label("NIXOS_MINIMAL_27.05"));
        // Previously installed Ringo partitions must remain selectable for reinstallation
        assert!(!is_live_media_label("RINGO_ROOT"));
        assert!(!is_live_media_label("RINGO_EFI"));
        assert!(!is_live_media_label("nixos"));
    }

    #[test]
    fn install_config_target_aligns_sp_none_and_deferred_sp() {
        assert_eq!(select_install_config_name(SpModeChoice::None, false), "ringo");
        assert_eq!(select_install_config_name(SpModeChoice::Intel, false), "ringo-sp");
        assert_eq!(select_install_config_name(SpModeChoice::Amd, false), "ringo-sp");
        assert_eq!(select_install_config_name(SpModeChoice::Nvidia, false), "ringo-sp");
        assert_eq!(select_install_config_name(SpModeChoice::Amd, true), "ringo-8gb");
    }
}
