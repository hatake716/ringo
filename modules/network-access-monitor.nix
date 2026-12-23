# 拒否された着信の記録と通知。既存の通信許可・DROP の判断は変更しない。
{ config, lib, pkgs, ringoInstall, ... }:

let
  sp = config.ringo.spMode;
  netCfg = sp.settings.wifiDisabledDesktopNet;
  # Fire TV の遮断・kernel ログは維持し、DHCP に左右されない MAC で通知だけ除外する。
  monitor = pkgs.writeShellApplication {
    name = "network-access-monitor";
    text = ''
      exec ${pkgs.localPackages.services-rs}/bin/network-access-monitor \
        --journalctl ${pkgs.systemd}/bin/journalctl \
        ${lib.optionalString (netCfg.blockedMac != "") "--mute-source-mac ${netCfg.blockedMac}"} \
        --notify-send ${pkgs.libnotify}/bin/notify-send "$@"
    '';
  };
in
lib.mkIf (sp.features.wifiDisabledDesktopNet && netCfg.networkAccessMonitorEnable) {
  assertions = [
    {
      assertion = config.networking.firewall.backend == "iptables";
      message = "network-access-monitor のログ制限は NixOS の iptables バックエンド用です。";
    }
  ];

  networking.firewall = {
    # TCP SYN 専用ログも有効にすると同じ拒否が二重に記録される。
    logRefusedConnections = false;
    logRefusedPackets = true;
    logRefusedUnicastsOnly = true;

    # 固定した nixpkgs の標準 LOG ルールにはレート制限がないため、
    # LOG だけを置き換える。チェーン先頭の非ユニキャスト除外と末尾の
    # 拒否処理を残す。各 IP バージョンにつき 10 件/秒、初期バースト 50 件。
    # 記録は間引かれるので、監視の件数は全パケット数ではない。
    extraCommands = lib.mkAfter ''
      for firewall_cmd in iptables ip6tables; do
        "$firewall_cmd" -w -D nixos-fw-log-refuse \
          -j LOG --log-level info --log-prefix "refused packet: "
        "$firewall_cmd" -w -I nixos-fw-log-refuse 2 \
          -m limit --limit 10/second --limit-burst 50 \
          -j LOG --log-level info --log-prefix "refused packet: "
      done
    '';
  };

  # 全 journal の容量上限は modules/maintenance.nix の 5 GiB を共有する。
  services.journald.settings.Journal.Storage = "persistent";

  environment.systemPackages = [ monitor ];

  systemd.services.network-access-monitor = {
    description = "Detect repeated refused inbound network traffic";
    after = [ "systemd-journald.service" "firewall.service" ];
    serviceConfig = {
      Type = "oneshot";
      User = ringoInstall.userName;
      Group = "users";
      SupplementaryGroups = [ "systemd-journal" ];
      ExecStart = "${monitor}/bin/network-access-monitor --state-dir /var/lib/network-access-monitor";
      StateDirectory = "network-access-monitor";
      StateDirectoryMode = "0700";
      UMask = "0077";
      TimeoutStartSec = "30s";
      MemoryMax = "128M";
      NoNewPrivileges = true;
      ProtectSystem = "strict";
      # /run/user/$UID/bus への通知に必要。ホーム本体は別に隠す。
      ProtectHome = "read-only";
      InaccessiblePaths = [ "/home" "/root" ];
      PrivateTmp = true;
      PrivateDevices = true;
      ProtectKernelTunables = true;
      ProtectKernelModules = true;
      ProtectControlGroups = true;
      RestrictSUIDSGID = true;
      RestrictAddressFamilies = [ "AF_UNIX" ];
      LockPersonality = true;
    };
  };

  # GUI がなくても検知して記録し、保留した通知はログイン後に再送する。
  systemd.timers.network-access-monitor = {
    description = "Check refused network traffic every minute";
    wantedBy = [ "timers.target" ];
    timerConfig = {
      OnBootSec = "1min";
      OnUnitActiveSec = "1min";
      AccuracySec = "1s";
      Unit = "network-access-monitor.service";
    };
  };
}
