# ログイン中のホストから win11 の USB 機器を選択する。
{ config, lib, pkgs, ringoInstall ? { userName = "ringo"; }, ... }:

let
  servicesRs = pkgs.localPackages.services-rs;
  # 管理者のパスワードなしで実行できるのは、この「win11 の USB 機器を 1 台
  # 切り替える」だけ。要求は標準入力で受け、中身は自分で取り直した一覧との
  # 照合にしか使わない (libvirt へ渡す XML は一覧から作る)。引数は受け取らない。
  usbHelper = "${servicesRs}/bin/win11-usb-switch";
in
{
  config = lib.mkIf (config.virtualisation.libvirtd.enable && config.ringo.spMode.features.virtualisation && config.ringo.spMode.settings.virtualisation.usbTrayEnable) {
    # トレイが `sudo -n` で呼ぶ。末尾の "" は引数つきの実行を許さない指定。
    security.sudo.extraRules = lib.mkAfter [{
      users = [ ringoInstall.userName ];
      runAs = "root";
      commands = [{
        command = ''${usbHelper} ""'';
        options = [ "NOPASSWD" ];
      }];
    }];
    systemd.user.services.win11-usb-tray = {
      description = "Windows 11 USB トレイ";
      wantedBy = [ "graphical-session.target" ];
      partOf = [ "graphical-session.target" ];
      after = [ "graphical-session.target" ];
      unitConfig.ConditionUser = ringoInstall.userName;
      environment = {
        WIN11_USB_HELPER = usbHelper;
      };
      serviceConfig = {
        ExecStart = "${servicesRs}/bin/win11-usb-tray ${pkgs.zenity}/bin/zenity";
        Restart = "on-failure";
        RestartSec = "3s";
      };
    };
  };
}
