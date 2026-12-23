//! Deterministic JSON serialization for `/etc/nixos/ringo-install.json` and
//! `/etc/nixos/sp-mode-overrides.json`, aligned 1:1 with `modules/ringo-profile.nix`
//! and `desktop/ringo/apps/gtk-apps-rs/crates/system-settings/src/sp_mode.rs`.

use crate::model::{BootMode, InstallAnswers, SpModeChoice};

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

const ALL_HEAVY_APPS: &[&str] = &[
    "antigravity",
    "chatgpt",
    "claude-desktop",
    "com.adobe.Reader",
    "com.discordapp.Discord",
    "com.google.AndroidStudio",
    "com.mojang.Minecraft",
    "com.moonlight_stream.Moonlight",
    "com.obsproject.Studio",
    "com.spotify.Client",
    "com.tradingview.tradingview",
    "com.usebottles.bottles",
    "com.vscodium.codium",
    "com.xnview.XnConvert",
    "ffmpeg-full",
    "flatpak-builder",
    "fr.handbrake.ghb",
    "gparted",
    "io.gitlab.adhami3310.Impression",
    "io.gitlab.ilshat_apps.gitpulsar",
    "librepods",
    "md.obsidian.Obsidian",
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

/// Generates `/etc/nixos/sp-mode-overrides.json` matching `SpFullPreset` / `default_standard_8gb`.
pub fn render_sp_mode_overrides_json(choice: SpModeChoice) -> String {
    let enabled = choice.is_sp();
    let apps_entries: Vec<String> = ALL_HEAVY_APPS
        .iter()
        .map(|k| format!("        {}: {}", json_escape(k), enabled))
        .collect();
    let apps_block = apps_entries.join(",\n");

    let (
        gpu_vendor,
        cpu_vendor,
        lact_enable,
        opencl_enable,
        overdrive_enable,
        no_sys_mem_limit,
        intel_compute,
        intel_guc,
        nvidia_cuda_tools,
        thermald_enable,
        hwmon_modules,
        kvm_amd_avic,
        kvm_intel_nested,
    ) = match choice {
        SpModeChoice::None => (
            "auto", "auto", false, false, false, false, false, false, false, false, "", false,
            false,
        ),
        SpModeChoice::Intel => (
            "intel",
            "intel",
            false,
            false,
            false,
            false,
            true,
            true,
            false,
            true,
            "coretemp",
            false,
            true,
        ),
        SpModeChoice::Amd => (
            "amd", "amd", true, true, true, true, false, false, false, false, "k10temp", true,
            false,
        ),
        SpModeChoice::Nvidia => (
            "nvidia", "auto", false, false, false, false, false, false, true, false, "", true, true,
        ),
    };

    // Generic SP presets keep Wi-Fi enabled and extraStorage off (no dev-machine disk UUIDs).
    let generic_feat = enabled;

    format!(
        r#"{{
  "features": {{
    "amdDualGpu": {generic_feat},
    "androidContinuity": {generic_feat},
    "androidDev": {generic_feat},
    "dropbox": {generic_feat},
    "extraStorage": false,
    "googleDrive": {generic_feat},
    "heavyFlatpakApps": {generic_feat},
    "highMemoryTuning": {generic_feat},
    "onlineAccounts": {generic_feat},
    "peripheralsAndCooling": {generic_feat},
    "pipewireEchoCancel": {generic_feat},
    "steamGaming": {generic_feat},
    "strataAi": {generic_feat},
    "sunshine": {generic_feat},
    "tailscale": {generic_feat},
    "virtualisation": {generic_feat},
    "wifiDisabledDesktopNet": false
  }},
  "schemaVersion": 1,
  "settings": {{
    "amdDualGpu": {{
      "computeGpuPci": "",
      "cpuVendor": {cpu_vendor},
      "disablePcieAspm": false,
      "disableRunpm": false,
      "displayGpuPci": "",
      "dualGpuEnable": false,
      "gpuVendor": {gpu_vendor},
      "hsaOverrideGfxVersion": "",
      "intelComputeRuntimeEnable": {intel_compute},
      "intelDriverMode": "iHD",
      "intelGuCEnable": {intel_guc},
      "lactEnable": {lact_enable},
      "mesaShaderCacheMaxSize": "10G",
      "noSystemMemLimit": {no_sys_mem_limit},
      "nvidiaCudaToolsEnable": {nvidia_cuda_tools},
      "nvidiaDgpuPci": "",
      "nvidiaDriverBranch": "stable",
      "nvidiaIgpuPci": "",
      "nvidiaIgpuVendor": "intel",
      "nvidiaOpenKernel": true,
      "nvidiaPowerManagement": true,
      "nvidiaPrimeOffload": false,
      "openclEnable": {opencl_enable},
      "overdriveEnable": {overdrive_enable},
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
      "includeCreativeSuite": {enabled},
      "includeDesktopAiApps": {enabled},
      "includeDevAndGameApps": {enabled},
      "pinRenderNode": false
    }},
    "highMemoryTuning": {{
      "ananicyEnable": true,
      "autoOptimiseStore": true,
      "journalRuntimeMaxUse": "256M",
      "journalSystemMaxUse": "5G",
      "minFreeKbytes": 262144,
      "nixCores": 0,
      "nixMaxJobs": "auto",
      "swappiness": 100,
      "thpMode": "always",
      "tmpUseZram": true,
      "unlimitedMemlock": true,
      "vfsCachePressure": 50,
      "watermarkScaleFactor": 300,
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
      "hwmonSensorModules": {hwmon_modules},
      "inputRemapperEnable": true,
      "openlogiEnable": false,
      "openrgbEnable": true,
      "qmkKeyboardEnable": false,
      "ratbagdEnable": true,
      "solaarEnable": false,
      "steelLegendRgbEnable": false,
      "thermaldEnable": {thermald_enable}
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
      "kvmAmdAvic": {kvm_amd_avic},
      "kvmIntelNested": {kvm_intel_nested},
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
  "spModeEnabled": {enabled}
}}
"#,
        cpu_vendor = json_escape(cpu_vendor),
        gpu_vendor = json_escape(gpu_vendor),
        hwmon_modules = json_escape(hwmon_modules),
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
    fn sp_presets_match_expected_vendors() {
        let none = render_sp_mode_overrides_json(SpModeChoice::None);
        assert!(none.contains("\"spModeEnabled\": false"));
        assert!(none.contains("\"heavyFlatpakApps\": false"));
        assert!(none.contains("\"org.blender.Blender\": false"));

        let intel = render_sp_mode_overrides_json(SpModeChoice::Intel);
        assert!(intel.contains("\"spModeEnabled\": true"));
        assert!(intel.contains("\"gpuVendor\": \"intel\""));
        assert!(intel.contains("\"thermaldEnable\": true"));
        assert!(intel.contains("\"extraStorage\": false"));
        assert!(intel.contains("\"wifiDisabledDesktopNet\": false"));

        let amd = render_sp_mode_overrides_json(SpModeChoice::Amd);
        assert!(amd.contains("\"gpuVendor\": \"amd\""));
        assert!(amd.contains("\"lactEnable\": true"));
        assert!(amd.contains("\"openclEnable\": true"));
        assert!(amd.contains("\"overdriveEnable\": true"));

        let nvidia = render_sp_mode_overrides_json(SpModeChoice::Nvidia);
        assert!(nvidia.contains("\"gpuVendor\": \"nvidia\""));
        assert!(nvidia.contains("\"nvidiaOpenKernel\": true"));
        assert!(nvidia.contains("\"nvidiaCudaToolsEnable\": true"));
    }
}
