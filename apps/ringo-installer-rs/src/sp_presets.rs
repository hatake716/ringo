//! Deterministic serialization for `/etc/nixos/ringo-install.json`,
//! `/etc/nixos/sp-mode-overrides.json`, `/etc/nixos/flake.nix`,
//! `/etc/nixos/local.nix`, and `/etc/nixos/flatpak-apps.json`.

use crate::model::{BootMode, InstallAnswers};

/// Generates the thin host `/etc/nixos/flake.nix` backed by `inputs.ringo`.
pub fn render_host_flake_nix(channel: &str) -> String {
    let ch = channel.trim();
    let effective_channel = if ch.is_empty() { "stable" } else { ch };
    format!(
        r#"{{
  description = "Ringo OS Host Configuration";

  inputs.ringo.url = "github:hatake716/ringo/{effective_channel}";

  outputs = {{ ringo, ... }}:
    ringo.lib.mkHost {{
      hostDir = ./.;
    }};
}}
"#
    )
}

/// Generates the initial empty `/etc/nixos/local.nix` host customization module.
pub fn render_initial_local_nix() -> String {
    r#"# Host-specific declarative NixOS overrides and extra packages.
# This file is preserved across Ringo OS updates (`nix flake update ringo`).
#
# ホスト固有の追加パッケージや宣言的設定はここに記述してください。
# OS アップデート時もこのファイルの内容は安全に保持されます。
{ config, lib, pkgs, ... }:

{
  # Example:
  # environment.systemPackages = with pkgs; [
  #   htop
  # ];
}
"#
    .to_string()
}

/// Generates the initial empty declarative Flatpak manifest `/etc/nixos/flatpak-apps.json`.
pub fn render_initial_flatpak_apps_json() -> String {
    r#"{
  "excludedSystemApps": [],
  "excludedUserApps": [],
  "schemaVersion": 1,
  "systemApps": [],
  "systemRemotes": [],
  "userApps": [],
  "userRemotes": []
}
"#
    .to_string()
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_opt_str(opt: Option<&str>) -> String {
    match opt {
        Some(s) if !s.is_empty() => json_escape(s),
        _ => "null".to_string(),
    }
}

fn json_str_array(items: &[&str]) -> String {
    let inner: Vec<String> = items.iter().map(|s| json_escape(s)).collect();
    format!("[{}]", inner.join(", "))
}

/// Generates `/etc/nixos/ringo-install.json`.
pub fn render_install_json(answers: &InstallAnswers) -> String {
    let region = answers.region();
    let admin_opt = if answers.user_is_admin {
        None
    } else {
        answers.admin_name.as_deref()
    };
    let grub_dev = match answers.boot_mode {
        BootMode::Bios => answers.target_disk.as_ref().map(|d| d.path.as_str()),
        BootMode::Uefi => None,
    };
    let dual_boot = answers.is_dual_boot();
    let efi_mount = answers.efi_mount_point();

    format!(
        r#"{{
  "schemaVersion": 1,
  "hostName": {host},
  "language": {lang},
  "keyboardLayout": {kb},
  "timeZone": {tz},
  "region": {region_code},
  "regionLocale": {region_locale},
  "ntpServers": {ntp},
  "userName": {user},
  "userIsAdmin": {is_admin},
  "adminName": {admin},
  "bootMode": {boot_mode},
  "grubDevice": {grub_dev},
  "dualBoot": {dual_boot},
  "efiMountPoint": {efi_mount}
}}
"#,
        host = json_escape(&answers.host_name),
        lang = json_escape(answers.language.code()),
        kb = json_escape(answers.keyboard.code()),
        tz = json_escape(&answers.timezone),
        region_code = json_escape(region.code),
        region_locale = json_escape(region.locale),
        ntp = json_str_array(region.ntp_servers),
        user = json_escape(&answers.user_name),
        is_admin = answers.user_is_admin,
        admin = json_opt_str(admin_opt),
        boot_mode = json_escape(answers.boot_mode.code()),
        grub_dev = json_opt_str(grub_dev),
        dual_boot = dual_boot,
        efi_mount = json_opt_str(efi_mount),
    )
}

const OPTIONAL_HEAVY_APPS: &[&str] = &[
    "com.discordapp.Discord",
    "com.google.AndroidStudio",
    "com.mojang.Minecraft",
    "com.moonlight_stream.Moonlight",
    "com.obsproject.Studio",
    "com.spotify.Client",
    "com.tradingview.tradingview",
    "com.usebottles.bottles",
    "com.xnview.XnConvert",
    "ffmpeg-full",
    "flatpak-builder",
    "fr.handbrake.ghb",
    "gparted",
    "io.gitlab.adhami3310.Impression",
    "io.gitlab.ilshat_apps.gitpulsar",
    "librepods",
    "net.davidotek.pupgui2",
    "net.retrodeck.retrodeck",
    "org.audacityteam.Audacity",
    "org.blender.Blender",
    "org.freecad.FreeCAD",
    "org.gimp.GIMP",
    "org.kde.kdenlive",
    "org.kde.krita",
    "org.mozilla.thunderbird",
    "org.musescore.MuseScore",
    "org.remmina.Remmina",
    "rustc",
];

/// Generates the clean initial `/etc/nixos/sp-mode-overrides.json` for a newly installed
/// standard Ringo OS host (all SP features off, zero dev-machine hardware identifiers).
/// Users extend their system after boot via AI agent prompts in System Settings -> Ringo SP Mode.
pub fn render_standard_sp_overrides_json() -> String {
    let apps_entries: Vec<String> = OPTIONAL_HEAVY_APPS
        .iter()
        .map(|k| format!("        {}: false", json_escape(k)))
        .collect();
    let apps_block = apps_entries.join(",\n");

    format!(
        r#"{{
  "features": {{
    "amdDualGpu": false,
    "androidContinuity": false,
    "androidDev": false,
    "dropbox": false,
    "extraStorage": false,
    "googleDrive": false,
    "heavyFlatpakApps": false,
    "highMemoryTuning": false,
    "onlineAccounts": false,
    "peripheralsAndCooling": false,
    "pipewireEchoCancel": false,
    "steamGaming": false,
    "strataAi": false,
    "sunshine": false,
    "tailscale": false,
    "virtualisation": false,
    "wifiDisabledDesktopNet": false
  }},
  "schemaVersion": 1,
  "settings": {{
    "amdDualGpu": {{
      "computeGpuPci": "",
      "cpuVendor": "auto",
      "disablePcieAspm": false,
      "disableRunpm": false,
      "displayGpuPci": "",
      "dualGpuEnable": false,
      "gpuVendor": "auto",
      "hsaOverrideGfxVersion": "",
      "intelComputeRuntimeEnable": false,
      "intelDriverMode": "iHD",
      "intelGuCEnable": false,
      "lactEnable": false,
      "mesaShaderCacheMaxSize": "10G",
      "noSystemMemLimit": false,
      "nvidiaCudaToolsEnable": false,
      "nvidiaDgpuPci": "",
      "nvidiaDriverBranch": "stable",
      "nvidiaIgpuPci": "",
      "nvidiaIgpuVendor": "intel",
      "nvidiaOpenKernel": true,
      "nvidiaPowerManagement": true,
      "nvidiaPrimeOffload": false,
      "openclEnable": false,
      "overdriveEnable": false,
      "powerProfilesDaemonEnable": true,
      "rasdaemonEnable": true
    }},
    "androidContinuity": {{
      "airdropBackground": true,
      "kdeconnectEnable": true,
      "virtualCameraEnable": true,
      "virtualCameraLabel": "Android Camera",
      "virtualCameraNr": 42
    }},
    "androidDev": {{
      "buildToolsVersion": "36.0.0",
      "cmakeVersion": "3.22.1",
      "ndkVersion": "29.0.14206865",
      "platformVersion": "36"
    }},
    "dropbox": {{
      "autoStart": true
    }},
    "extraStorage": {{
      "backupUuid": "",
      "deferAhciToStage2": false,
      "enableBtrfsScrub": false,
      "enableNtfsExfatSupport": true,
      "enableSmartd": true,
      "mounts": [],
      "raidArrays": [],
      "raidUuid": "",
      "steamUuid": ""
    }},
    "googleDrive": {{
      "dirCacheTime": "72h",
      "goGc": 20,
      "goMemLimit": "48MiB",
      "mountPoint": "/mnt/googledrive",
      "remoteName": "googledrive",
      "vfsCacheMaxSize": "50G"
    }},
    "heavyFlatpakApps": {{
      "apps": {{
{apps_block}
      }},
      "includeCreativeSuite": false,
      "includeDesktopAiApps": false,
      "includeDevAndGameApps": false,
      "pinRenderNode": false
    }},
    "highMemoryTuning": {{
      "ananicyEnable": true,
      "autoOptimiseStore": false,
      "autoPrebuildEnable": false,
      "journalRuntimeMaxUse": "256M",
      "journalSystemMaxUse": "5G",
      "minFreeKbytes": 262144,
      "nixCores": 4,
      "nixKeepOutputs": true,
      "nixMaxJobs": "4",
      "swappiness": 150,
      "thpMode": "madvise",
      "tmpUseZram": false,
      "unlimitedMemlock": true,
      "vfsCachePressure": 100,
      "watermarkScaleFactor": 50,
      "zramMemoryPercent": 30
    }},
    "onlineAccounts": {{
      "goaEnable": true
    }},
    "peripheralsAndCooling": {{
      "blendfarmAllowedCidr": "",
      "blendfarmBroadcastPort": 16342,
      "blendfarmComputeBackend": "standard",
      "blendfarmEnable": true,
      "blendfarmOpenFirewall": false,
      "blendfarmPort": 15000,
      "coolerControlEnable": true,
      "elecomMouseEnable": false,
      "fanStudioBoardName": "",
      "fanStudioBoardVendor": "",
      "fanStudioEnable": false,
      "fanStudioProfile": "",
      "fanStudioProfileFile": "",
      "hwmonSensorModules": "",
      "inputRemapperEnable": true,
      "openlogiEnable": false,
      "openrgbEnable": true,
      "qmkKeyboardEnable": false,
      "ratbagdEnable": true,
      "solaarEnable": false,
      "steelLegendRgbEnable": false,
      "thermaldEnable": false
    }},
    "pipewireEchoCancel": {{
      "delayAgnostic": true,
      "extendedFilter": true,
      "gainControl": false,
      "noiseSuppression": false,
      "priority": 3000
    }},
    "steamGaming": {{
      "dualGpuDefaultsTimer": false,
      "enable32BitGraphics": true,
      "gamemodeEnable": true,
      "gamescopeEnable": true,
      "gpuScreenRecorderEnable": true,
      "localNetworkTransfers": true,
      "remotePlay": true
    }},
    "strataAi": {{
      "lanAllowedCidr": "192.168.0.0/24",
      "lanPort": 8080,
      "opencodeEnable": true
    }},
    "sunshine": {{
      "allowTailscaleWebUi": true,
      "port": 47989,
      "trayEnable": true
    }},
    "tailscale": {{
      "autoConnectOnBoot": true,
      "trayEnable": true
    }},
    "virtualisation": {{
      "dockerEnable": true,
      "gpuAccelMode": "auto",
      "kvmAmdAvic": false,
      "kvmIntelNested": false,
      "libvirtEnable": true,
      "lookingGlassShmMiB": 128,
      "passthroughGpuPci": "",
      "sambaShareEnable": false,
      "sambaSubnet": "192.168.122.0/24",
      "syncGpuPerformanceProfile": true,
      "usbTrayEnable": false,
      "win11VfioEnable": false
    }},
    "wifiDisabledDesktopNet": {{
      "blockedMac": "",
      "disableWpaSupplicant": false,
      "enableSsh": false,
      "lanInterface": "",
      "networkAccessMonitorEnable": true,
      "outboundMonitorEnable": true,
      "sshAllowedCidr": "192.168.0.0/24",
      "tcpMaxBufMiB": 32
    }}
  }},
  "spModeEnabled": false
}}
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DiskInfo, KeyboardLayout, Language};

    #[test]
    fn install_json_serializes_cleanly() {
        let mut a = InstallAnswers::default();
        a.language = Language::English;
        a.keyboard = KeyboardLayout::English;
        a.timezone = "America/New_York".into();
        a.region_code = "US".into();
        a.user_name = "alice".into();
        a.user_is_admin = false;
        a.admin_name = Some("sysadmin".into());
        a.boot_mode = BootMode::Bios;
        a.target_disk = Some(DiskInfo {
            path: "/dev/vda".into(),
            size_bytes: 64 * 1024 * 1024 * 1024,
            model: "QEMU".into(),
            transport: "virtio".into(),
            removable: false,
        });

        let js = render_install_json(&a);
        assert!(js.contains("\"language\": \"en\""));
        assert!(js.contains("\"keyboardLayout\": \"us\""));
        assert!(js.contains("\"regionLocale\": \"en_US.UTF-8\""));
        assert!(js.contains("\"userName\": \"alice\""));
        assert!(js.contains("\"userIsAdmin\": false"));
        assert!(js.contains("\"adminName\": \"sysadmin\""));
        assert!(js.contains("\"bootMode\": \"bios\""));
        assert!(js.contains("\"grubDevice\": \"/dev/vda\""));
        assert!(js.contains("\"dualBoot\": false"));
        assert!(js.contains("\"efiMountPoint\": null"));

        // UEFI dual-boot serializes dualBoot=true and efiMountPoint="/boot/efi"
        let mut db = InstallAnswers::default();
        db.boot_mode = BootMode::Uefi;
        db.user_name = "ringo".into();
        db.install_mode = crate::model::InstallTargetMode::FreePartition {
            target: crate::model::PartitionTarget::UnallocatedSpace(
                crate::model::FreeSpaceRegion {
                    disk_path: "/dev/nvme0n1".into(),
                    start_bytes: 100 * crate::model::GIB,
                    end_bytes: 200 * crate::model::GIB - 1,
                    size_bytes: 100 * crate::model::GIB,
                    inside_extended: false,
                },
            ),
            shared_esp: None,
            create_new_esp: true,
            create_bios_grub: false,
        };
        let js_db = render_install_json(&db);
        assert!(js_db.contains("\"bootMode\": \"uefi\""));
        assert!(js_db.contains("\"grubDevice\": null"));
        assert!(js_db.contains("\"dualBoot\": true"));
        assert!(js_db.contains("\"efiMountPoint\": \"/boot/efi\""));
    }

    #[test]
    fn standard_sp_overrides_are_clean_and_generic() {
        let none = render_standard_sp_overrides_json();
        assert!(none.contains("\"spModeEnabled\": false"));
        assert!(none.contains("\"heavyFlatpakApps\": false"));
        assert!(!none.contains("\"com.adobe.Reader\":"));
        assert!(!none.contains("\"md.obsidian.Obsidian\":"));
        assert!(!none.contains("\"com.vscodium.codium\":"));
        assert!(none.contains("\"org.blender.Blender\": false"));
        assert!(none.contains("\"gpuVendor\": \"auto\""));
        assert!(none.contains("\"extraStorage\": false"));
        assert!(none.contains("\"wifiDisabledDesktopNet\": false"));
        assert!(none.contains("\"autoOptimiseStore\": false"));
        assert!(none.contains("\"autoPrebuildEnable\": false"));
        assert!(none.contains("\"nixKeepOutputs\": true"));
        assert!(none.contains("\"nixMaxJobs\": \"4\""));
        assert!(none.contains("\"nixCores\": 4"));
        assert!(none.contains("\"swappiness\": 150"));
        assert!(none.contains("\"thpMode\": \"madvise\""));
        assert!(none.contains("\"tmpUseZram\": false"));
        assert!(none.contains("\"vfsCachePressure\": 100"));
        assert!(none.contains("\"watermarkScaleFactor\": 50"));
    }

    #[test]
    fn host_flake_local_and_flatpak_templates_are_valid() {
        let flake = render_host_flake_nix("stable");
        assert!(flake.contains("inputs.ringo.url = \"github:hatake716/ringo/stable\";"));
        assert!(flake.contains("ringo.lib.mkHost"));
        assert!(flake.contains("hostDir = ./.;"));

        let flake_default = render_host_flake_nix("");
        assert!(flake_default.contains("github:hatake716/ringo/stable"));

        let local = render_initial_local_nix();
        assert!(local.contains("{ config, lib, pkgs, ... }:"));

        let flatpak = render_initial_flatpak_apps_json();
        assert!(flatpak.contains("\"schemaVersion\": 1"));
        assert!(flatpak.contains("\"userApps\": []"));
    }
}
