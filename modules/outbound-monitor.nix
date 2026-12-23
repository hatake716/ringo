# アウトバウンド接続の記録と検知。直近 30 日分のログを保持する。
# 監視・ログ記録は継続し、デスクトップ通知は `--no-notify` で一時停止中
# （再開時は ExecStart から `--no-notify` を外す）。
{ config, lib, pkgs, ringoInstall, ... }:

let
  monitor = pkgs.writeShellApplication {
    name = "outbound-monitor";
    text = ''
      exec ${pkgs.localPackages.services-rs}/bin/outbound-monitor \
        --ss ${pkgs.iproute2}/bin/ss \
        --notify-send ${pkgs.libnotify}/bin/notify-send "$@"
    '';
  };
in
lib.mkIf (config.ringo.spMode.features.wifiDisabledDesktopNet && config.ringo.spMode.settings.wifiDisabledDesktopNet.outboundMonitorEnable) {
  environment.systemPackages = [ monitor ];

  systemd.services.outbound-monitor = {
    description = "Monitor outbound TCP connections for unusual destinations";
    after = [ "network-online.target" ];
    wants = [ "network-online.target" ];
    serviceConfig = {
      Type = "oneshot";
      User = ringoInstall.userName;
      Group = "users";
      ExecStart = "${monitor}/bin/outbound-monitor --state-dir /var/lib/outbound-monitor --no-notify";
      StateDirectory = "outbound-monitor";
      StateDirectoryMode = "0750";
      UMask = "0027";
      TimeoutStartSec = "30s";
      MemoryMax = "64M";
      NoNewPrivileges = true;
      ProtectSystem = "strict";
      # 通知で /run/user/1000/bus にアクセスするため、ホーム以外を隠す。
      ProtectHome = "read-only";
      InaccessiblePaths = [ "/home" "/root" ];
      PrivateTmp = true;
      PrivateDevices = true;
      ProtectKernelTunables = true;
      ProtectKernelModules = true;
      ProtectControlGroups = true;
      RestrictSUIDSGID = true;
      # ss は netlink でカーネルに接続し、notify-send は AF_UNIX で D-Bus を使う。
      RestrictAddressFamilies = [ "AF_UNIX" "AF_NETLINK" ];
      LockPersonality = true;
    };
  };

  # 2 分ごとにスキャン。監視・ログ記録は継続し、デスクトップ通知は `--no-notify` で一時停止中
  # （再開時は ExecStart から `--no-notify` を外す）。
  systemd.timers.outbound-monitor = {
    description = "Scan outbound connections every 2 minutes";
    wantedBy = [ "timers.target" ];
    timerConfig = {
      OnBootSec = "2min";
      OnUnitActiveSec = "2min";
      AccuracySec = "5s";
      RandomizedDelaySec = "30s";
      Unit = "outbound-monitor.service";
    };
  };
}
