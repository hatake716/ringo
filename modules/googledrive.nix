# Google Drive を内蔵ドライブとして常時マウントする (rclone, SP googleDrive)。
# 認証情報は ~/.config/rclone/rclone.conf にだけ置く (リポジトリには入れない)。
{ config, lib, pkgs, utils, ringoInstall, ... }:

let
  sp = config.ringo.spMode;
  gdCfg = sp.settings.googleDrive;
  user = ringoInstall.userName;
  inherit (config.users.users.${user}) group home;
  remote = gdCfg.remoteName;
  mountPoint = gdCfg.mountPoint;
  cacheDir = "/var/cache/googledrive";
  rcloneConf = "${home}/.config/rclone/rclone.conf";
  rclone = lib.getExe pkgs.rclone;
  fusermount = "${config.security.wrapperDir}/fusermount3";

  authorized = pkgs.writeShellScript "googledrive-authorized" ''
    ${rclone} --config ${rcloneConf} config show ${remote} 2>/dev/null \
      | ${pkgs.gnugrep}/bin/grep -q '^token = '
  '';

  networkReady = pkgs.writeShellScript "googledrive-wait-for-network" ''
    for ((attempt = 0; attempt < 10; attempt++)); do
      if ${pkgs.curl}/bin/curl --head --silent --output /dev/null \
        --connect-timeout 2 --max-time 2 https://www.googleapis.com/; then
        exit 0
      fi
      ${pkgs.coreutils}/bin/sleep 1
    done
    echo "Google Drive: connectivity probe timed out; trying rclone directly" >&2
    exit 0
  '';

  warmCache = pkgs.writeShellScript "googledrive-warm-cache" ''
    uid="$(${pkgs.coreutils}/bin/id -u)"
    ${pkgs.glib}/bin/gio info ${mountPoint} >/dev/null 2>&1 || true
    ${pkgs.coreutils}/bin/ls -la \
      ${mountPoint} \
      ${mountPoint}/.Trash \
      "${mountPoint}/.Trash-$uid" \
      "${mountPoint}/.Trash-$uid/files" \
      "${mountPoint}/.Trash-$uid/info" \
      "${mountPoint}/.Trash-$uid/expunged" >/dev/null 2>&1 || true
  '';
in
lib.mkIf sp.features.googleDrive {
  assertions = [
    {
      assertion = config.programs.fuse.enable && config.programs.fuse.userAllowOther;
      message = "modules/googledrive.nix: programs.fuse.userAllowOther が必要です (modules/packages.nix で宣言)。";
    }
  ];

  systemd.services.googledrive = {
    description = "Google Drive (rclone mount ${mountPoint})";
    wants = [ "network-online.target" ];
    after = [ "network-online.target" ];
    path = [ "/run/wrappers" ];
    unitConfig.RequiresMountsFor = home;
    restartIfChanged = false;
    serviceConfig = {
      Type = "notify";
      User = user;
      Group = group;
      Environment = [
        "GOGC=${toString gdCfg.goGc}"
        "GOMEMLIMIT=${gdCfg.goMemLimit}"
      ];
      ExecCondition = authorized;
      ExecStartPre = [
        networkReady
        "-${fusermount} -uz ${mountPoint}"
        "+${pkgs.coreutils}/bin/install -d -o ${user} -g ${group} -m 0755 ${mountPoint}"
      ];
      ExecStart = utils.escapeSystemdExecArgs [
        rclone "mount" "${remote}:" mountPoint
        "--config" rcloneConf
        "--cache-dir" cacheDir
        "--vfs-cache-mode" "full"
        "--vfs-cache-max-size" gdCfg.vfsCacheMaxSize
        "--vfs-cache-max-age" "24h"
        "--dir-cache-time" gdCfg.dirCacheTime
        "--allow-other" "--default-permissions" "--umask" "077"
        "--log-systemd"
      ];
      ExecStartPost = "-${warmCache}";
      ExecStopPost = "-${fusermount} -uz ${mountPoint}";
      CacheDirectory = "googledrive";
      CacheDirectoryMode = "0700";
      SuccessExitStatus = "143";
      Restart = "on-failure";
      RestartSec = "5s";
      TimeoutStartSec = "120s";
      TimeoutStopSec = "45s";
    };
  };

  systemd.timers.googledrive = {
    description = "Start Google Drive without blocking the desktop";
    wantedBy = [ "timers.target" ];
    timerConfig = {
      OnBootSec = "10s";
      AccuracySec = "1s";
    };
  };

  systemd.paths.googledrive = {
    description = "rclone の設定が保存されたら Google Drive をマウントする";
    wantedBy = [ "multi-user.target" ];
    pathConfig.PathChanged = rcloneConf;
  };
}
