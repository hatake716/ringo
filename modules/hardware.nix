# modules/hardware.nix — 汎用ハードウェア支援 (AMD / Intel / NVIDIA GPU・CPU マイクロコード・Bluetooth・周辺機器)。
#
# 既定 (SP amdDualGpu = false): Intel / AMD のオープンソースドライバによる汎用省電力構成。
# SP amdDualGpu = true: gpuVendor (auto / amd / intel / nvidia) と cpuVendor (auto / amd / intel) に応じて最適化。

{ pkgs, config, lib, ... }:

let
  sp = config.ringo.spMode;
  gpuOn = sp.features.amdDualGpu;
  gpuCfg = sp.settings.amdDualGpu;
  gpuVendor = if gpuOn then gpuCfg.gpuVendor else "auto";
  cpuVendor = if gpuOn then gpuCfg.cpuVendor else "auto";
  periph = sp.features.peripheralsAndCooling;
  periphCfg = sp.settings.peripheralsAndCooling;
  want32Bit = sp.features.steamGaming && sp.settings.steamGaming.enable32BitGraphics;
  nvidiaPkg = config.boot.kernelPackages.nvidiaPackages.${gpuCfg.nvidiaDriverBranch};
  primeActive =
    gpuOn
    && gpuVendor == "nvidia"
    && gpuCfg.nvidiaPrimeOffload
    && gpuCfg.nvidiaIgpuPci != ""
    && gpuCfg.nvidiaDgpuPci != "";
in
lib.mkMerge [
  {
    ## ---- 共通グラフィックス / initrd / ファームウェア / Bluetooth -------------

    boot.initrd.compressor = "lz4";

    hardware.graphics = {
      enable = true;
      enable32Bit = want32Bit;
    };

    environment.sessionVariables = {
      NIXOS_OZONE_WL = "1";
    };

    hardware.enableAllFirmware = true;
    hardware.enableRedistributableFirmware = true;
    services.fwupd.enable = true;

    ## ---- Bluetooth ----------------------------------------------------------

    hardware.bluetooth.enable = true;
    systemd.user.services.bluetooth-tray = {
      description = "Bluetooth DefaultAgent and Status Tray (Rust)";
      after = [ "graphical-session.target" ];
      partOf = [ "graphical-session.target" ];
      wantedBy = [ "graphical-session.target" ];
      environment = {
        ZENITY_BIN = "${pkgs.zenity}/bin/zenity";
        RFKILL_BIN = "${pkgs.util-linux}/bin/rfkill";
        SYSTEM_SETTINGS_BIN = "/run/current-system/sw/bin/nixos-system-settings";
      };
      serviceConfig = {
        ExecStart = "${pkgs.localPackages.services-rs}/bin/bluetooth-agent-tray";
        Restart = "on-failure";
        RestartSec = "3s";
      };
    };

    systemd.services.systemd-rfkill.enable = false;
    systemd.sockets.systemd-rfkill.enable = false;

    # 外部モニターの DDC/CI 輝度制御 (/dev/i2c-*)。
    hardware.i2c.enable = true;
    services.udev.extraRules = ''
      SUBSYSTEM=="i2c-dev", KERNEL=="i2c-[0-9]*", TAG+="uaccess"
    '';
  }

  ## ---- CPU マイクロコード (auto / amd / intel) ------------------------------
  (lib.mkIf (cpuVendor == "amd") {
    hardware.cpu.amd.updateMicrocode = true;
    hardware.cpu.amd.microcodePackage = pkgs.microcode-amd;
    hardware.cpu.x86.msr.enable = true;
  })

  (lib.mkIf (cpuVendor == "intel") {
    hardware.cpu.intel.updateMicrocode = lib.mkDefault true;
  })

  (lib.mkIf (cpuVendor == "auto") {
    hardware.cpu.intel.updateMicrocode = lib.mkDefault true;
    hardware.cpu.amd.updateMicrocode = lib.mkDefault true;
  })

  ## ---- 共通 GPU 制御・エラー監視 (LACT / rasdaemon) -------------------------
  (lib.mkIf gpuOn {
    services.lact.enable = gpuCfg.lactEnable;
    hardware.rasdaemon.enable = gpuCfg.rasdaemonEnable;
    hardware.rasdaemon.record = gpuCfg.rasdaemonEnable;
  })

  ## ---- GPU ベンダー別構成: AMD Radeon / ROCm --------------------------------
  (lib.mkIf (gpuOn && gpuVendor == "amd") {
    boot.initrd.kernelModules = [ "amdgpu" ];
    services.xserver.videoDrivers = [ "amdgpu" ];

    hardware.graphics.extraPackages = [
      pkgs.libva
      pkgs.vulkan-tools
    ];

    hardware.amdgpu.opencl.enable = gpuCfg.openclEnable;
    hardware.amdgpu.overdrive.enable = gpuCfg.overdriveEnable;

    environment.variables =
      {
        RUSTICL_ENABLE = "radeonsi";
        AMD_VULKAN_ICD = "RADV";
        LIBVA_DRIVER_NAME = "radeonsi";
      }
      // lib.optionalAttrs (gpuCfg.hsaOverrideGfxVersion != "") {
        HSA_OVERRIDE_GFX_VERSION = gpuCfg.hsaOverrideGfxVersion;
      };
  })

  ## ---- GPU ベンダー別構成: Intel Iris / UHD / Arc ---------------------------
  (lib.mkIf (gpuOn && gpuVendor == "intel") {
    services.xserver.videoDrivers = [ "modesetting" ];

    hardware.graphics.extraPackages = [
      pkgs.intel-media-driver
      pkgs.intel-vaapi-driver
      pkgs.vpl-gpu-rt
      pkgs.libva
      pkgs.vulkan-tools
    ] ++ lib.optionals gpuCfg.intelComputeRuntimeEnable [
      pkgs.intel-compute-runtime
    ];

    environment.variables = {
      LIBVA_DRIVER_NAME = gpuCfg.intelDriverMode;
    };
  })

  ## ---- GPU ベンダー別構成: NVIDIA GeForce / RTX -----------------------------
  (lib.mkIf (gpuOn && gpuVendor == "nvidia") {
    # proprietary / nvidia-open 使用時は nouveau および Linux 7.4 Rust Nova モジュールとの PCI 競合を確実に防ぐ。
    boot.blacklistedKernelModules = [ "nouveau" "nova_core" "nova_drm" ];
    services.xserver.videoDrivers = [ "nvidia" ];

    hardware.nvidia = {
      modesetting.enable = true;
      open = gpuCfg.nvidiaOpenKernel;
      powerManagement.enable = gpuCfg.nvidiaPowerManagement;
      nvidiaSettings = true;
      package = nvidiaPkg;
    } // lib.optionalAttrs primeActive {
      prime = {
        offload = {
          enable = true;
          enableOffloadCmd = true;
        };
        nvidiaBusId = gpuCfg.nvidiaDgpuPci;
      } // (if gpuCfg.nvidiaIgpuVendor == "amd" then {
        amdgpuBusId = gpuCfg.nvidiaIgpuPci;
      } else {
        intelBusId = gpuCfg.nvidiaIgpuPci;
      });
    };

    hardware.graphics.extraPackages = [
      pkgs.nvidia-vaapi-driver
      pkgs.libva
      pkgs.vulkan-tools
    ] ++ lib.optionals (primeActive && gpuCfg.nvidiaIgpuVendor == "intel") [
      pkgs.intel-media-driver
      pkgs.vpl-gpu-rt
    ];

    environment.variables =
      {
        NVD_BACKEND = "direct";
      }
      // lib.optionalAttrs (!primeActive) {
        LIBVA_DRIVER_NAME = "nvidia";
        GBM_BACKEND = "nvidia-drm";
        __GLX_VENDOR_LIBRARY_NAME = "nvidia";
      };
  })

  ## ---- 既定・汎用自動構成 (8 GB 標準 / gpuVendor = auto) --------------------
  (lib.mkIf (gpuVendor == "auto") {
    hardware.graphics.extraPackages = [
      pkgs.intel-media-driver
      pkgs.intel-vaapi-driver
      pkgs.vpl-gpu-rt
      pkgs.libva
    ];

    environment.variables = lib.mkIf (!gpuOn) {
      LIBVA_DRIVER_NAME = "iHD";
    };
  })

  # SP peripheralsAndCooling: 汎用入力機器・RGB・冷却制御（OpenLogi / ratbagd / Input Remapper / Solaar / QMK / OpenRGB / CoolerControl / thermald 等）。
  (lib.mkIf periph {
    hardware.logitech.wireless.enable = periphCfg.ratbagdEnable || periphCfg.solaarEnable;
    services.ratbagd.enable = periphCfg.ratbagdEnable;
    services.input-remapper.enable = periphCfg.inputRemapperEnable;

    hardware.keyboard.qmk.enable = periphCfg.qmkKeyboardEnable;
    hardware.keyboard.qmk.keychronSupport = periphCfg.qmkKeyboardEnable;

    services.hardware.openrgb = lib.mkIf periphCfg.openrgbEnable {
      enable = true;
      package = pkgs.openrgb-with-all-plugins;
      motherboard =
        if cpuVendor == "amd" then "amd"
        else if cpuVendor == "intel" then "intel"
        else null;
    };

    programs.coolercontrol.enable = periphCfg.coolerControlEnable;

    services.thermald.enable = periphCfg.thermaldEnable;

    programs.openlogi.enable = periphCfg.openlogiEnable;

    systemd.user.services.openlogi-agent = lib.mkIf periphCfg.openlogiEnable {
      description = "OpenLogi background agent";
      wantedBy = [ "graphical-session.target" ];
      after = [ "graphical-session.target" ];
      partOf = [ "graphical-session.target" ];

      serviceConfig = {
        ExecStart = "${config.programs.openlogi.package}/bin/openlogi-agent";
        Restart = "on-failure";
        RestartSec = 5;
      };
    };

    services.udev.packages =
      lib.optionals periphCfg.elecomMouseEnable [ pkgs.localPackages.elecom-mouse-rs ]
      ++ lib.optionals periphCfg.steelLegendRgbEnable [ pkgs.localPackages.steel-legend-rgb-rs ];
  })
]
