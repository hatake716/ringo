# Tailscale への接続をシステムトレイからオンオフする。
#
# トレイは root 権限を持たない。許可するのは sudoers で登録した
# 「tailscaled.service を起動する」「停止する」の 2 スクリプトだけ (引数は取らない)。
{ config, lib, pkgs, ringoInstall ? { userName = "ringo"; }, ... }:

let
  connect = pkgs.writeShellApplication {
    name = "tailscale-connect";
    runtimeInputs = [ pkgs.systemd ];
    text = ''exec systemctl start tailscaled.service'';
  };
  disconnect = pkgs.writeShellApplication {
    name = "tailscale-disconnect";
    runtimeInputs = [ pkgs.systemd ];
    text = ''exec systemctl stop tailscaled.service'';
  };
  tray = pkgs.localPackages.services-rs;
in
{
  config = lib.mkIf config.services.tailscale.enable {
    environment.systemPackages = [ connect disconnect ];

    # トレイが `sudo -n` で呼ぶ。末尾の "" は引数つきの実行を許さない指定。
    security.sudo.extraRules = lib.mkAfter [{
      users = [ ringoInstall.userName ];
      runAs = "root";
      commands = [
        { command = ''${connect} ""''; options = [ "NOPASSWD" ]; }
        { command = ''${disconnect} ""''; options = [ "NOPASSWD" ]; }
      ];
    }];

    # autoConnectOnBoot が true のときはブート時に自動接続する。
    systemd.services.tailscaled.wantedBy =
      lib.mkIf config.ringo.spMode.settings.tailscale.autoConnectOnBoot [ "multi-user.target" ];

    systemd.user.services.tailscale-tray = lib.mkIf config.ringo.spMode.settings.tailscale.trayEnable {
      description = "Tailscale 接続トレイ";
      wantedBy = [ "graphical-session.target" ];
      partOf = [ "graphical-session.target" ];
      after = [ "graphical-session.target" ];
      unitConfig.ConditionUser = ringoInstall.userName;
      serviceConfig = {
        ExecStart = "${tray}/bin/tailscale-tray ${lib.getExe connect} ${lib.getExe disconnect} ${pkgs.wl-clipboard}/bin/wl-copy";
        Restart = "on-failure";
        RestartSec = "3s";
      };
    };
  };
}
