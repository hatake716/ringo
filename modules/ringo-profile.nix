# modules/ringo-profile.nix — Ringo 8 GB 標準プロファイルと Ringo SPモードの統一オプション定義。
#
# - 既定値 (ringo.spMode.enable = false): RAM 8 GB クラスの省メモリ標準プロファイル。
# - Ringo SPモード (ringo.spMode.enable = true): デスクトップ・ワークステーション向け拡張プロファイル。
# - sp-mode-overrides.json: 「システム設定 → システム → SPモード」から書き出される宣言的上書き。
{ config, lib, pkgs, ... }:

let
  cfg = config.ringo.spMode;
  inherit (lib) mkOption types;

  storageMountSubmodule = types.submodule {
    options = {
      mountPoint = mkOption {
        type = types.str;
        default = "/mnt/data";
        description = "Mount point path (e.g. /mnt/data).";
      };
      device = mkOption {
        type = types.str;
        default = "";
        description = "Device path, UUID=..., or LABEL=... identifier.";
      };
      fsType = mkOption {
        type = types.enum [ "ext4" "btrfs" "xfs" "ntfs3" "exfat" "vfat" "auto" ];
        default = "ext4";
        description = "Filesystem type.";
      };
      options = mkOption {
        type = types.str;
        default = "rw,nofail,noatime";
        description = "Comma-separated mount options.";
      };
      hideInFileManager = mkOption {
        type = types.bool;
        default = false;
        description = "Append x-gvfs-hide to mount options.";
      };
      shareInVm = mkOption {
        type = types.bool;
        default = false;
        description = "Expose this mount over VM-only Samba when virtualisation Samba sharing is enabled.";
      };
    };
  };

  raidArraySubmodule = types.submodule {
    options = {
      deviceName = mkOption {
        type = types.str;
        default = "/dev/md/data";
        description = "MD RAID array device path (e.g. /dev/md/backup).";
      };
      level = mkOption {
        type = types.enum [ "raid0" "raid1" "raid5" "raid6" "raid10" ];
        default = "raid1";
        description = "MD RAID level (loads corresponding kernel module automatically).";
      };
      uuid = mkOption {
        type = types.str;
        default = "";
        description = "mdadm array UUID (4 colon-separated hex groups).";
      };
      metadata = mkOption {
        type = types.str;
        default = "1.2";
        description = "mdadm metadata format (e.g. 1.2, 1.0, 0.90).";
      };
      arrayName = mkOption {
        type = types.str;
        default = "";
        description = "Optional mdadm array name (e.g. ringo:backup).";
      };
    };
  };

  featureNames = [
    "highMemoryTuning"
    "amdDualGpu"
    "wifiDisabledDesktopNet"
    "dropbox"
    "googleDrive"
    "steamGaming"
    "sunshine"
    "virtualisation"
    "strataAi"
    "tailscale"
    "extraStorage"
    "onlineAccounts"
    "androidContinuity"
    "peripheralsAndCooling"
    "pipewireEchoCancel"
    "androidDev"
    "heavyFlatpakApps"
  ];

  # Typed default specs for settings (mirrors modules/ringo-profile.nix & sp_mode.rs contract).
  knownSettingKeys = {
    highMemoryTuning = [
      "thpMode" "zramMemoryPercent" "tmpUseZram" "minFreeKbytes"
      "watermarkScaleFactor" "swappiness" "vfsCachePressure" "unlimitedMemlock"
      "ananicyEnable" "nixMaxJobs" "nixCores" "autoOptimiseStore"
      "nixKeepOutputs" "autoPrebuildEnable"
      "journalRuntimeMaxUse" "journalSystemMaxUse"
    ];
    amdDualGpu = [
      "gpuVendor" "cpuVendor" "dualGpuEnable" "powerProfilesDaemonEnable"
      "displayGpuPci" "computeGpuPci" "hsaOverrideGfxVersion"
      "mesaShaderCacheMaxSize" "lactEnable" "openclEnable" "overdriveEnable"
      "rasdaemonEnable" "disableRunpm" "disablePcieAspm" "noSystemMemLimit"
      "intelDriverMode" "intelComputeRuntimeEnable" "intelGuCEnable"
      "nvidiaDriverBranch" "nvidiaOpenKernel" "nvidiaPowerManagement"
      "nvidiaCudaToolsEnable" "nvidiaPrimeOffload" "nvidiaIgpuVendor"
      "nvidiaIgpuPci" "nvidiaDgpuPci"
    ];
    wifiDisabledDesktopNet = [
      "disableWpaSupplicant" "lanInterface" "tcpMaxBufMiB" "enableSsh"
      "sshAllowedCidr" "blockedMac" "networkAccessMonitorEnable"
      "outboundMonitorEnable"
    ];
    dropbox = [ "autoStart" ];
    googleDrive = [
      "remoteName" "mountPoint" "vfsCacheMaxSize" "dirCacheTime"
      "goMemLimit" "goGc"
    ];
    steamGaming = [
      "dualGpuDefaultsTimer" "gamemodeEnable" "gamescopeEnable"
      "gpuScreenRecorderEnable" "localNetworkTransfers" "remotePlay"
      "enable32BitGraphics"
    ];
    sunshine = [ "port" "allowTailscaleWebUi" "trayEnable" ];
    virtualisation = [
      "dockerEnable" "libvirtEnable" "win11VfioEnable" "gpuAccelMode"
      "passthroughGpuPci" "lookingGlassShmMiB" "syncGpuPerformanceProfile"
      "sambaShareEnable" "sambaSubnet" "kvmAmdAvic" "kvmIntelNested"
      "usbTrayEnable"
    ];
    strataAi = [ "opencodeEnable" "lanAllowedCidr" "lanPort" ];
    tailscale = [ "autoConnectOnBoot" "trayEnable" ];
    extraStorage = [
      "steamUuid" "backupUuid" "raidUuid" "deferAhciToStage2"
      "enableSmartd" "enableBtrfsScrub" "enableNtfsExfatSupport"
      "mounts" "raidArrays"
    ];
    onlineAccounts = [ "goaEnable" ];
    androidContinuity = [
      "airdropBackground" "kdeconnectEnable" "virtualCameraEnable"
      "virtualCameraNr" "virtualCameraLabel"
    ];
    peripheralsAndCooling = [
      "openlogiEnable" "ratbagdEnable" "inputRemapperEnable" "solaarEnable"
      "qmkKeyboardEnable" "openrgbEnable" "coolerControlEnable" "thermaldEnable"
      "hwmonSensorModules" "fanStudioEnable" "fanStudioBoardVendor"
      "fanStudioBoardName" "fanStudioProfile" "fanStudioProfileFile"
      "blendfarmEnable" "blendfarmPort" "blendfarmBroadcastPort"
      "blendfarmOpenFirewall" "blendfarmAllowedCidr" "blendfarmComputeBackend"
      "elecomMouseEnable" "steelLegendRgbEnable"
    ];
    pipewireEchoCancel = [
      "extendedFilter" "delayAgnostic" "gainControl" "noiseSuppression"
      "priority"
    ];
    androidDev = [ "platformVersion" "buildToolsVersion" "ndkVersion" "cmakeVersion" ];
    heavyFlatpakApps = [
      "pinRenderNode" "includeCreativeSuite" "includeDevAndGameApps"
      "includeDesktopAiApps" "apps"
    ];
  };

  rawOverrides =
    if cfg.overridesFile != null && builtins.pathExists cfg.overridesFile then
      builtins.fromJSON (builtins.readFile cfg.overridesFile)
    else
      { };

  overrideFeatures =
    if rawOverrides ? features && builtins.isAttrs rawOverrides.features then
      rawOverrides.features
    else
      { };

  overrideSettings =
    if rawOverrides ? settings && builtins.isAttrs rawOverrides.settings then
      rawOverrides.settings
    else
      { };

  boolOpt = default: description: mkOption {
    type = types.bool;
    inherit default description;
  };
  strOpt = default: description: mkOption {
    type = types.str;
    inherit default description;
  };
  intOpt = default: description: mkOption {
    type = types.int;
    inherit default description;
  };

  spModeApply = pkgs.writeShellApplication {
    name = "ringo-sp-mode-apply";
    runtimeInputs = [ pkgs.coreutils pkgs.jq ];
    text = ''
      if [ "$#" -ge 1 ] && [ -n "$1" ]; then
        src="$1"
      elif [ -n "''${SUDO_USER:-}" ] && [ "$SUDO_USER" != "root" ]; then
        user_home=""
        while IFS=: read -r u _ _ _ _ h _; do
          if [ "$u" = "$SUDO_USER" ]; then
            user_home="$h"
            break
          fi
        done < /etc/passwd
        if [ -z "$user_home" ]; then
          echo "ringo-sp-mode-apply: could not resolve home directory for user: $SUDO_USER" >&2
          exit 1
        fi
        src="''${user_home}/.config/ringo/sp-mode.json"
      else
        src="''${XDG_CONFIG_HOME:-$HOME/.config}/ringo/sp-mode.json"
      fi
      dst="/etc/nixos/sp-mode-overrides.json"

      if [ ! -f "$src" ]; then
        echo "ringo-sp-mode-apply: input file not found: $src" >&2
        exit 1
      fi

      if ! jq -e '
        type == "object"
        and ((has("spModeEnabled") | not) or (.spModeEnabled | type == "boolean"))
        and ((has("features") | not) or (.features | type == "object"))
        and ((has("settings") | not) or (.settings | type == "object"))
      ' "$src" >/dev/null; then
        echo "ringo-sp-mode-apply: invalid JSON structure in $src" >&2
        exit 2
      fi

      owner=""
      if [ "$(id -u)" -eq 0 ]; then
        if [ -e "$dst" ]; then
          owner="$(stat -c '%u:%g' "$dst" 2>/dev/null || true)"
        elif [ -d /etc/nixos ]; then
          owner="$(stat -c '%u:%g' /etc/nixos 2>/dev/null || true)"
        fi
      fi

      tmp="$(mktemp /etc/nixos/.sp-mode-overrides.json.XXXXXX)"
      trap 'rm -f "$tmp"' EXIT
      jq -S '{
        schemaVersion: (.schemaVersion // 1),
        spModeEnabled: .spModeEnabled,
        features: (.features // {}),
        settings: (.settings // {})
      } | del(.. | nulls)' "$src" > "$tmp"
      chmod 0644 "$tmp"
      if [ -n "$owner" ]; then
        chown "$owner" "$tmp"
      fi
      mv -f "$tmp" "$dst"
      trap - EXIT

      target="#ringo"
      if jq -e '.spModeEnabled == true' "$dst" >/dev/null 2>&1; then
        target="#ringo-sp"
      fi
      echo "Saved SP mode overrides to $dst"
      echo "Apply with: sudo nixos-rebuild switch --flake /etc/nixos''${target} --no-update-lock-file"
    '';
  };
in
{
  options.ringo.spMode = {
    enable = mkOption {
      type = types.bool;
      default = false;
      description = "Enable Ringo SP Mode (full main-PC profile). Defaults to false (8 GB Intel laptop profile).";
    };

    overridesFile = mkOption {
      type = types.nullOr types.path;
      default = null;
      description = "Optional JSON file generated by System Settings to override SP mode features and detail settings.";
    };

    features = lib.genAttrs featureNames (name: mkOption {
      type = types.bool;
      default = false;
      description = "Enable SP Mode feature '${name}'.";
    });

    settings = {
      highMemoryTuning = {
        thpMode = mkOption {
          type = types.enum [ "always" "madvise" "never" ];
          default = "madvise";
          description = "Transparent Huge Pages mode when highMemoryTuning is enabled.";
        };
        zramMemoryPercent = intOpt 30 "zramSwap memoryPercent when highMemoryTuning is enabled.";
        tmpUseZram = boolOpt false "Mount /tmp on zram.";
        minFreeKbytes = intOpt 262144 "vm.min_free_kbytes value.";
        watermarkScaleFactor = intOpt 50 "vm.watermark_scale_factor value.";
        swappiness = intOpt 150 "vm.swappiness value.";
        vfsCachePressure = intOpt 100 "vm.vfs_cache_pressure value.";
        unlimitedMemlock = boolOpt true "Set systemd DefaultLimitMEMLOCK=infinity.";
        ananicyEnable = boolOpt true "Enable ananicy-cpp with CachyOS rules.";
        nixMaxJobs = strOpt "4" "nix.settings.max-jobs value (auto or integer string).";
        nixCores = intOpt 4 "nix.settings.cores value (0 = all).";
        autoOptimiseStore = boolOpt false "Enable nix.settings.auto-optimise-store.";
        nixKeepOutputs = boolOpt true "Keep intermediate build outputs (crane cargoArtifacts, kernel dev headers) across GC on high-memory machines.";
        autoPrebuildEnable = boolOpt false "Enable weekly non-destructive pre-update & cache build timer (opt-in workstation automation).";
        journalRuntimeMaxUse = strOpt "256M" "journald RuntimeMaxUse.";
        journalSystemMaxUse = strOpt "5G" "journald SystemMaxUse.";
      };

      amdDualGpu = {
        gpuVendor = mkOption {
          type = types.enum [ "auto" "amd" "intel" "nvidia" ];
          default = "amd";
          description = "Primary GPU vendor profile (auto, amd, intel, nvidia).";
        };
        cpuVendor = mkOption {
          type = types.enum [ "auto" "amd" "intel" ];
          default = "amd";
          description = "CPU vendor for microcode and virtualization defaults (auto, amd, intel).";
        };
        dualGpuEnable = boolOpt true "Enable dual-GPU separation (display GPU + compute/VM GPU).";
        powerProfilesDaemonEnable = boolOpt false "Use power-profiles-daemon instead of fixed desktop CPU/GPU governor.";
        displayGpuPci = strOpt "0000:06:00.0" "Primary display GPU PCI address (empty = auto).";
        computeGpuPci = strOpt "0000:0b:00.0" "Secondary compute/gaming/VFIO GPU PCI address (empty = single GPU).";
        hsaOverrideGfxVersion = strOpt "11.0.1" "AMD ROCm HSA_OVERRIDE_GFX_VERSION value (empty disables).";
        mesaShaderCacheMaxSize = strOpt "10G" "MESA_SHADER_CACHE_MAX_SIZE value.";
        lactEnable = boolOpt true "Enable LACT GPU control daemon (AMD/NVIDIA/Intel supported GPUs).";
        openclEnable = boolOpt true "Enable ROCm OpenCL (AMD GPU).";
        overdriveEnable = boolOpt true "Enable amdgpu Overdrive ppfeaturemask (AMD GPU).";
        rasdaemonEnable = boolOpt true "Enable rasdaemon hardware error recording.";
        disableRunpm = boolOpt true "Pass amdgpu.runpm=0 kernel parameter (AMD GPU).";
        disablePcieAspm = boolOpt true "Pass pcie_aspm=off kernel parameter.";
        noSystemMemLimit = boolOpt true "Pass amdgpu.no_system_mem_limit=1 kernel parameter (AMD GPU).";
        intelDriverMode = mkOption {
          type = types.enum [ "iHD" "i965" ];
          default = "iHD";
          description = "Intel VA-API driver (iHD for Gen8+/Arc, i965 for older Gen7 and earlier).";
        };
        intelComputeRuntimeEnable = boolOpt true "Enable Intel OpenCL / Level Zero compute runtime.";
        intelGuCEnable = boolOpt true "Pass i915.enable_guc=3 for Intel GuC/HuC firmware acceleration.";
        nvidiaDriverBranch = mkOption {
          type = types.enum [ "stable" "production" "beta" "latest" ];
          default = "stable";
          description = "NVIDIA kernel driver package branch.";
        };
        nvidiaOpenKernel = boolOpt true "Use NVIDIA open kernel module (Turing / RTX 20 series and newer).";
        nvidiaPowerManagement = boolOpt true "Enable NVIDIA suspend/resume VRAM power management.";
        nvidiaCudaToolsEnable = boolOpt false "Install NVIDIA monitoring/compute helper tools (nvtop-nvidia).";
        nvidiaPrimeOffload = boolOpt false "Enable NVIDIA PRIME Render Offload for hybrid iGPU + dGPU laptops.";
        nvidiaIgpuVendor = mkOption {
          type = types.enum [ "intel" "amd" ];
          default = "intel";
          description = "Integrated GPU vendor for NVIDIA PRIME offload.";
        };
        nvidiaIgpuPci = strOpt "" "Integrated GPU bus ID for PRIME offload (e.g. PCI:0:2:0).";
        nvidiaDgpuPci = strOpt "" "Discrete NVIDIA GPU bus ID for PRIME offload (e.g. PCI:1:0:0).";
      };

      wifiDisabledDesktopNet = {
        disableWpaSupplicant = boolOpt true "Disable wpa_supplicant on wired-only systems.";
        lanInterface = strOpt "enp8s0" "Primary wired LAN interface name.";
        tcpMaxBufMiB = intOpt 32 "Max TCP/socket buffer size in MiB.";
        enableSsh = boolOpt true "Enable OpenSSH bound to loopback and LAN interface.";
        sshAllowedCidr = strOpt "192.168.0.0/24" "LAN CIDR allowed to reach SSH (empty allows entire LAN interface).";
        blockedMac = strOpt "" "MAC address blocked in mangle PREROUTING (empty disables).";
        networkAccessMonitorEnable = boolOpt true "Enable refused inbound packet monitor.";
        outboundMonitorEnable = boolOpt true "Enable outbound TCP connection monitor.";
      };

      dropbox = {
        autoStart = boolOpt true "Auto-start Dropbox Flatpak on login.";
      };

      googleDrive = {
        remoteName = strOpt "googledrive" "rclone remote name.";
        mountPoint = strOpt "/mnt/googledrive" "Mount point path.";
        vfsCacheMaxSize = strOpt "50G" "rclone --vfs-cache-max-size.";
        dirCacheTime = strOpt "72h" "rclone --dir-cache-time.";
        goMemLimit = strOpt "48MiB" "Go runtime GOMEMLIMIT for rclone.";
        goGc = intOpt 20 "Go runtime GOGC for rclone.";
      };

      steamGaming = {
        dualGpuDefaultsTimer = boolOpt true "Enable periodic steam-dual-gpu-defaults user timer.";
        gamemodeEnable = boolOpt true "Enable GameMode daemon.";
        gamescopeEnable = boolOpt true "Enable gamescope micro-compositor.";
        gpuScreenRecorderEnable = boolOpt true "Enable gpu-screen-recorder.";
        localNetworkTransfers = boolOpt true "Open Steam local network transfer ports.";
        remotePlay = boolOpt true "Open Steam Remote Play ports.";
        enable32BitGraphics = boolOpt true "Enable 32-bit Mesa/PipeWire ALSA libraries.";
      };

      sunshine = {
        port = intOpt 47989 "Sunshine base port.";
        allowTailscaleWebUi = boolOpt true "Allow Sunshine Web UI on tailscale0.";
        trayEnable = boolOpt true "Enable sunshine-tray user service.";
      };

      virtualisation = {
        dockerEnable = boolOpt true "Enable Docker daemon (socket-activated).";
        libvirtEnable = boolOpt true "Enable libvirt/QEMU/KVM and virt-manager.";
        win11VfioEnable = boolOpt true "Enable Windows 11 GPU VFIO hook and Looking Glass support.";
        gpuAccelMode = mkOption {
          type = types.enum [ "auto" "vfio-passthrough" "virgl-3d" "none" ];
          default = "auto";
          description = "VM GPU hardware acceleration mode linked with GPU hardware settings.";
        };
        passthroughGpuPci = strOpt "" "Override PCI address for VFIO GPU passthrough (empty inherits GPU compute/VFIO PCI).";
        lookingGlassShmMiB = intOpt 128 "Looking Glass shared memory size in MiB.";
        syncGpuPerformanceProfile = boolOpt true "Coordinate host CPU/GPU performance mode when accelerated VMs run.";
        sambaShareEnable = boolOpt true "Enable Samba share for VMs over virbr0.";
        sambaSubnet = strOpt "192.168.122.0/24" "Subnet allowed for VM Samba share.";
        kvmAmdAvic = boolOpt true "Enable kvm-amd avic=1 on AMD CPUs.";
        kvmIntelNested = boolOpt true "Enable kvm-intel nested=1 on Intel CPUs.";
        usbTrayEnable = boolOpt true "Enable Windows 11 USB passthrough tray user service.";
      };

      strataAi = {
        opencodeEnable = boolOpt true "Enable OpenCode CLI/Desktop and mcp-nixos-rs.";
        lanAllowedCidr = strOpt "192.168.0.0/24" "CIDR allowed for Strata LAN API.";
        lanPort = intOpt 8080 "TCP port allowed for Strata LAN API.";
      };

      tailscale = {
        autoConnectOnBoot = boolOpt true "Auto-start tailscaled on boot.";
        trayEnable = boolOpt true "Enable tailscale-tray user service.";
      };

      extraStorage = {
        steamUuid = strOpt "" "Optional UUID for /mnt/steam (legacy override helper).";
        backupUuid = strOpt "" "Optional UUID for /mnt/backup (legacy override helper).";
        raidUuid = strOpt "" "Optional MD RAID1 UUID for /dev/md/backup (legacy override helper).";
        deferAhciToStage2 = boolOpt true "Defer ahci/md modules from initrd to Stage-2 udev.";
        enableSmartd = boolOpt false "Enable smartd S.M.A.R.T. disk health monitoring.";
        enableBtrfsScrub = boolOpt false "Enable periodic Btrfs auto-scrub.";
        enableNtfsExfatSupport = boolOpt true "Enable NTFS3 and exFAT filesystem support and tools.";
        mounts = mkOption {
          type = types.listOf storageMountSubmodule;
          default =
            lib.optionals (cfg.settings.extraStorage.steamUuid != "") [
              {
                mountPoint = "/mnt/steam";
                device = "UUID=${cfg.settings.extraStorage.steamUuid}";
                fsType = "ext4";
                options = "rw,nofail,noatime";
                hideInFileManager = false;
                shareInVm = true;
              }
            ]
            ++ lib.optionals (cfg.settings.extraStorage.backupUuid != "") [
              {
                mountPoint = "/mnt/backup";
                device = "UUID=${cfg.settings.extraStorage.backupUuid}";
                fsType = "ext4";
                options = "rw,nofail,noatime";
                hideInFileManager = true;
                shareInVm = true;
              }
            ];
          description = "List of additional storage mounts managed declaratively.";
        };
        raidArrays = mkOption {
          type = types.listOf raidArraySubmodule;
          default = lib.optionals (cfg.settings.extraStorage.raidUuid != "") [
            {
              deviceName = "/dev/md/backup";
              level = "raid1";
              uuid = cfg.settings.extraStorage.raidUuid;
              metadata = "1.2";
              arrayName = "ringo:backup";
            }
          ];
          description = "List of software MD RAID arrays (RAID 0/1/5/6/10).";
        };
      };

      onlineAccounts = {
        goaEnable = boolOpt true "Enable GNOME Online Accounts daemon.";
      };

      androidContinuity = {
        airdropBackground = boolOpt true "Run airdrop-rs LocalSend background listener.";
        kdeconnectEnable = boolOpt true "Enable KDE Connect (kdeconnect-rs).";
        virtualCameraEnable = boolOpt true "Enable v4l2loopback virtual camera.";
        virtualCameraNr = intOpt 42 "v4l2loopback video device number.";
        virtualCameraLabel = strOpt "Android Camera" "v4l2loopback card_label.";
      };

      peripheralsAndCooling = {
        openlogiEnable = boolOpt true "Enable OpenLogi and openlogi-agent.";
        ratbagdEnable = boolOpt true "Enable ratbagd and Logitech wireless support (Piper).";
        inputRemapperEnable = boolOpt false "Enable generic input-remapper service for any mouse/keyboard/gamepad.";
        solaarEnable = boolOpt false "Install Solaar GUI and Logitech Unifying/Bolt receiver support.";
        qmkKeyboardEnable = boolOpt false "Enable QMK/VIA/Vial keyboard udev rules and Vial configurator.";
        openrgbEnable = boolOpt false "Enable OpenRGB generic RGB lighting daemon and GUI (all motherboard/device vendors).";
        coolerControlEnable = boolOpt false "Enable CoolerControl universal fan/AIO/GPU cooling control.";
        thermaldEnable = boolOpt false "Enable thermald automatic thermal management daemon (Intel CPUs/laptops).";
        hwmonSensorModules = strOpt "nct6775" "Comma-separated hwmon sensor kernel modules to load (e.g. nct6775,it87,k10temp,coretemp).";
        fanStudioEnable = boolOpt true "Enable Fan Studio hwmon fan-curve daemon.";
        fanStudioBoardVendor = strOpt "ASRock" "DMI board_vendor guard for Fan Studio (empty skips vendor check).";
        fanStudioBoardName = strOpt "B550M Steel Legend" "DMI board_name guard for Fan Studio (empty skips board check).";
        fanStudioProfile = strOpt "CPU・吸気 静音・性能両立" "Default Fan Studio profile name (empty starts daemon without applying a preset).";
        fanStudioProfileFile = strOpt "" "Optional custom Fan Studio profiles JSON file path (empty uses built-in file).";
        blendfarmEnable = boolOpt true "Enable BlendFarm Rust distributed render server.";
        blendfarmPort = intOpt 15000 "BlendFarm server TCP listen port.";
        blendfarmBroadcastPort = intOpt 16342 "BlendFarm LAN discovery UDP broadcast port (0 disables broadcast).";
        blendfarmOpenFirewall = boolOpt false "Open firewall ports for BlendFarm LAN worker connections.";
        blendfarmAllowedCidr = strOpt "" "Optional LAN CIDR allowed to access BlendFarm ports (empty opens on all interfaces when firewall enabled).";
        blendfarmComputeBackend = mkOption {
          type = types.enum [ "standard" "auto" "cpu" "hip" "cuda" "oneapi" ];
          default = "standard";
          description = "Blender compute backend for BlendFarm worker (standard=cached CPU/env, auto=follow GPU vendor, hip/cuda/oneapi/cpu).";
        };
        elecomMouseEnable = boolOpt true "Install ELECOM IST PLUS mouse config app and udev rules.";
        steelLegendRgbEnable = boolOpt true "Install ASRock Steel Legend RGB app and udev rules.";
      };

      pipewireEchoCancel = {
        extendedFilter = boolOpt true "Enable WebRTC AEC extended_filter.";
        delayAgnostic = boolOpt true "Enable WebRTC AEC delay_agnostic.";
        gainControl = boolOpt false "Enable WebRTC AEC gain_control.";
        noiseSuppression = boolOpt false "Enable WebRTC AEC noise_suppression.";
        priority = intOpt 3000 "PipeWire node priority.session/driver.";
      };

      androidDev = {
        platformVersion = strOpt "36" "Android SDK platform version.";
        buildToolsVersion = strOpt "36.0.0" "Android SDK build-tools version.";
        ndkVersion = strOpt "29.0.14206865" "Android NDK version.";
        cmakeVersion = strOpt "3.22.1" "Android SDK CMake version.";
      };

      heavyFlatpakApps = {
        pinRenderNode = boolOpt true "Pin Chromium/Electron Flatpaks to display GPU render node.";
        includeCreativeSuite = boolOpt true "Include creative Flatpak apps (Blender, GIMP, Krita, etc.).";
        includeDevAndGameApps = boolOpt true "Include dev/game Flatpak apps (Android Studio, VSCodium, Discord, etc.).";
        includeDesktopAiApps = boolOpt true "Include desktop AI/build packages (Antigravity, Claude, ChatGPT, rustc, etc.).";
        apps = mkOption {
          type = types.attrsOf types.bool;
          default = {
            # 制作系 Flatpak (10)
            "com.obsproject.Studio" = cfg.settings.heavyFlatpakApps.includeCreativeSuite;
            "fr.handbrake.ghb" = cfg.settings.heavyFlatpakApps.includeCreativeSuite;
            "org.audacityteam.Audacity" = cfg.settings.heavyFlatpakApps.includeCreativeSuite;
            "org.blender.Blender" = cfg.settings.heavyFlatpakApps.includeCreativeSuite;
            "org.freecad.FreeCAD" = cfg.settings.heavyFlatpakApps.includeCreativeSuite;
            "org.gimp.GIMP" = cfg.settings.heavyFlatpakApps.includeCreativeSuite;
            "org.kde.kdenlive" = cfg.settings.heavyFlatpakApps.includeCreativeSuite;
            "org.kde.krita" = cfg.settings.heavyFlatpakApps.includeCreativeSuite;
            "com.xnview.XnConvert" = cfg.settings.heavyFlatpakApps.includeCreativeSuite;
            "org.musescore.MuseScore" = cfg.settings.heavyFlatpakApps.includeCreativeSuite;
            # 開発・ゲーム・コミュニケーション Flatpak (16)
            "com.adobe.Reader" = cfg.settings.heavyFlatpakApps.includeDevAndGameApps;
            "com.discordapp.Discord" = cfg.settings.heavyFlatpakApps.includeDevAndGameApps;
            "com.google.AndroidStudio" = cfg.settings.heavyFlatpakApps.includeDevAndGameApps;
            "com.mojang.Minecraft" = cfg.settings.heavyFlatpakApps.includeDevAndGameApps;
            "com.moonlight_stream.Moonlight" = cfg.settings.heavyFlatpakApps.includeDevAndGameApps;
            "com.spotify.Client" = cfg.settings.heavyFlatpakApps.includeDevAndGameApps;
            "com.tradingview.tradingview" = cfg.settings.heavyFlatpakApps.includeDevAndGameApps;
            "com.usebottles.bottles" = cfg.settings.heavyFlatpakApps.includeDevAndGameApps;
            "com.vscodium.codium" = cfg.settings.heavyFlatpakApps.includeDevAndGameApps;
            "io.gitlab.adhami3310.Impression" = cfg.settings.heavyFlatpakApps.includeDevAndGameApps;
            "io.gitlab.ilshat_apps.gitpulsar" = cfg.settings.heavyFlatpakApps.includeDevAndGameApps;
            "md.obsidian.Obsidian" = cfg.settings.heavyFlatpakApps.includeDevAndGameApps;
            "net.davidotek.pupgui2" = cfg.settings.heavyFlatpakApps.includeDevAndGameApps;
            "net.retrodeck.retrodeck" = cfg.settings.heavyFlatpakApps.includeDevAndGameApps;
            "org.mozilla.thunderbird" = cfg.settings.heavyFlatpakApps.includeDevAndGameApps;
            "org.remmina.Remmina" = cfg.settings.heavyFlatpakApps.includeDevAndGameApps;
            # デスクトップ AI・開発ビルドパッケージ (8)
            "antigravity" = cfg.settings.heavyFlatpakApps.includeDesktopAiApps;
            "claude-desktop" = cfg.settings.heavyFlatpakApps.includeDesktopAiApps;
            "chatgpt" = cfg.settings.heavyFlatpakApps.includeDesktopAiApps;
            "ffmpeg-full" = cfg.settings.heavyFlatpakApps.includeDesktopAiApps;
            "flatpak-builder" = cfg.settings.heavyFlatpakApps.includeDesktopAiApps;
            "gparted" = cfg.settings.heavyFlatpakApps.includeDesktopAiApps;
            "librepods" = cfg.settings.heavyFlatpakApps.includeDesktopAiApps;
            "rustc" = cfg.settings.heavyFlatpakApps.includeDesktopAiApps;
          };
          description = "Per-application enable/disable map for heavyFlatpakApps (Flatpak app IDs and Nix package keys).";
        };
      };
    };
  };

  config = {
    ringo.spMode.enable = lib.mkIf (rawOverrides ? spModeEnabled && builtins.isBool rawOverrides.spModeEnabled)
      (lib.mkOverride 900 rawOverrides.spModeEnabled);

    ringo.spMode.features = lib.genAttrs featureNames (name:
      if builtins.hasAttr name overrideFeatures && builtins.isBool overrideFeatures.${name} then
        lib.mkOverride 900 overrideFeatures.${name}
      else if name == "wifiDisabledDesktopNet" then
        lib.mkDefault false
      else
        lib.mkDefault cfg.enable
    );

    ringo.spMode.settings = lib.mapAttrs (feat: allowedKeys:
      let
        src =
          if builtins.hasAttr feat overrideSettings && builtins.isAttrs overrideSettings.${feat} then
            overrideSettings.${feat}
          else
            { };
      in
      lib.listToAttrs (lib.concatMap (key:
        if builtins.hasAttr key src then
          [ { name = key; value = lib.mkOverride 900 src.${key}; } ]
        else
          [ ]
      ) allowedKeys)
    ) knownSettingKeys;

    environment.etc."ringo/sp-mode-active.json".text = builtins.toJSON {
      schemaVersion = 1;
      profile = if cfg.enable then "sp-mode" else "standard-8gb";
      spModeEnabled = cfg.enable;
      features = cfg.features;
      settings = cfg.settings;
    };

    environment.systemPackages = [ spModeApply ];

    # wheel グループのユーザーが「システム設定 -> システム -> SPモード」から
    # パスワードなしで自身の ~/.config/ringo/sp-mode.json を /etc/nixos/sp-mode-overrides.json
    # へ検証付きで保存できるようにする（末尾の "" は引数なしの実行のみを許可）。
    security.sudo.extraRules = lib.mkAfter [{
      groups = [ "wheel" ];
      runAs = "root";
      commands = [{
        command = ''/run/current-system/sw/bin/ringo-sp-mode-apply ""'';
        options = [ "NOPASSWD" ];
      }];
    }];
  };
}
