# modules/gaming.nix — ゲーム環境: Steam・ゲーム支援ツール・ゲームストリーミング (SP steamGaming / sunshine)。

{ config, pkgs, lib, ... }:

let
  sp = config.ringo.spMode;
  gpuOn = sp.features.amdDualGpu;
  gpuCfg = sp.settings.amdDualGpu;
  isAmdGpu = gpuOn && gpuCfg.gpuVendor == "amd";
  isDualGpu = gpuOn && gpuCfg.dualGpuEnable;
  wantSteam = sp.features.steamGaming;
  stCfg = sp.settings.steamGaming;
  wantSunshine = sp.features.sunshine;
  suCfg = sp.settings.sunshine;
  steamDualGpu = pkgs.localPackages.steam-dual-gpu;
  steamDualGpuDefaults = pkgs.localPackages.steam-dual-gpu-defaults;
  sunshinePort = suCfg.port;
  gamemodeStart = pkgs.writeShellScript "gamemode-start" ''
    /run/wrappers/bin/sudo -n /run/current-system/sw/bin/gpu-perf-mode game || true
  '';
  gamemodeEnd = pkgs.writeShellScript "gamemode-end" ''
    if ${pkgs.systemd}/bin/systemctl --user is-active --quiet strata.service 2>/dev/null; then
      /run/wrappers/bin/sudo -n /run/current-system/sw/bin/gpu-perf-mode game-end-compute || true
    else
      /run/wrappers/bin/sudo -n /run/current-system/sw/bin/gpu-perf-mode game-end-idle || true
    fi
  '';
in
lib.mkMerge [
  (lib.mkIf wantSteam {
    ## ---- Steam ---------------------------------------------------------------
    programs.steam.enable = true;
    programs.steam.extraCompatPackages = [ pkgs.proton-ge-bin ];
    programs.steam.fontPackages = [ pkgs.migu ];
    programs.steam.localNetworkGameTransfers.openFirewall = stCfg.localNetworkTransfers;
    programs.steam.protontricks.enable = true;
    programs.steam.remotePlay.openFirewall = stCfg.remotePlay;
    programs.steam.package = pkgs.steam.override {
      extraEnv = {
        FONTCONFIG_PATH = "/etc/fonts";
        GTK_IM_MODULE = "fcitx";
        LANG = "ja_JP.UTF-8";
        LANGUAGE = "ja_JP.UTF-8";
        LC_ALL = "ja_JP.UTF-8";
        QT_IM_MODULE = "fcitx";
        XCURSOR_THEME = "Adwaita";
        XMODIFIERS = "@im=fcitx";
      } // lib.optionalAttrs isAmdGpu {
        AMD_VULKAN_ICD = "RADV";
      };
      extraPkgs = (p: (with p; [
        migu noto-fonts-cjk-sans gnome-themes-extra adwaita-icon-theme
        mangohud gamemode gamescope fcitx5 fcitx5-gtk fcitx5-mozc kdePackages.fcitx5-qt
      ]) ++ lib.optionals isDualGpu [ steamDualGpu steamDualGpuDefaults ]);
      extraProfile = lib.optionalString (isDualGpu && stCfg.dualGpuDefaultsTimer) ''
        # Apply steam-dual-gpu defaults before Steam starts (skip if Steam already running).
        ${steamDualGpuDefaults}/bin/steam-dual-gpu-defaults --wait-lock 2>&1 || true
      '';
    };

    hardware.steam-hardware.enable = true;
    environment.systemPackages = lib.optionals isDualGpu [ steamDualGpu steamDualGpuDefaults ];

    nixpkgs.overlays = [
      (_final: prev: {
        gamemode = prev.gamemode.overrideAttrs (old: {
          patches = (old.patches or []) ++ [
            ../pkgs/patches/gamemode-client-lifecycle.patch
            ../pkgs/patches/gamemode-ioprio.patch
          ];
        });
      })
    ];

    programs.gamemode.enable = stCfg.gamemodeEnable;
    programs.gamemode.settings = lib.mkIf stCfg.gamemodeEnable {
      general = {
        igpu_power_threshold = 10000;
        renice = 10;
        ioprio = 0;
        inhibit_screensaver = 1;
        softrealtime = "auto";
      };
      cpu = {
        desiredgov = "performance";
        defaultgov = "powersave";
      };
      custom = {
        start = "${gamemodeStart}";
        end = "${gamemodeEnd}";
      };
    };

    programs.gamescope.enable = stCfg.gamescopeEnable;
    programs.gamescope.capSysNice = stCfg.gamescopeEnable;
    programs.gpu-screen-recorder.enable = stCfg.gpuScreenRecorderEnable;

    systemd.user.services.steam-dual-gpu-defaults = lib.mkIf (isDualGpu && stCfg.dualGpuDefaultsTimer) {
      description = "Set steam-dual-gpu default LaunchOptions for Steam games";
      serviceConfig = { Type = "oneshot"; ExecStart = "${steamDualGpuDefaults}/bin/steam-dual-gpu-defaults"; };
    };
    systemd.user.timers.steam-dual-gpu-defaults = lib.mkIf (isDualGpu && stCfg.dualGpuDefaultsTimer) {
      description = "Periodically set steam-dual-gpu defaults for new Steam games";
      wantedBy = [ "timers.target" ];
      timerConfig = { OnStartupSec = "15s"; OnUnitActiveSec = "5min"; AccuracySec = "30s"; };
    };
  })

  (lib.mkIf wantSunshine {
    ## ---- ゲームストリーミング (Sunshine / Moonlight) -------------------------
    services.sunshine.enable = true;
    services.sunshine.autoStart = false;
    services.sunshine.capSysAdmin = true;
    services.sunshine.settings.port = sunshinePort;
    services.sunshine.package = pkgs.sunshine.overrideAttrs (old: {
      patches = (old.patches or []) ++ [ ../pkgs/patches/sunshine-repair-duplicate-client-certificates.patch ];
    });
    services.sunshine.openFirewall = false;
    networking.firewall.allowedTCPPorts = map (offset: sunshinePort + offset) [ (-5) 0 21 ];
    networking.firewall.allowedUDPPorts = map (offset: sunshinePort + offset) [ 9 10 11 13 21 ];
    networking.firewall.interfaces.tailscale0.allowedTCPPorts =
      lib.optionals suCfg.allowTailscaleWebUi [ (sunshinePort + 1) ];

    systemd.user.services.sunshine = {
      aliases = [ "app-dev.lizardbyte.app.Sunshine.service" ];
      serviceConfig.ExecStart = lib.mkForce
        "${config.security.wrapperDir}/sunshine port=${toString sunshinePort} origin_web_ui_allowed=wan system_tray=disabled upnp=disabled";
    };

    services.avahi.publish.enable = lib.mkForce null;
    services.avahi.publish.userServices = lib.mkForce null;
    services.avahi.settings.publish = {
      disable-publishing = false;
      disable-user-service-publishing = false;
      publish-addresses = true;
    };
  })
]
