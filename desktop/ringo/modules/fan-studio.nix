{ config, lib, pkgs, ringoInstall, ... }:

let
  sp = config.ringo.spMode;
  pCfg = sp.settings.peripheralsAndCooling;
  package = pkgs.localPackages.services-rs;

  sensorModules = builtins.filter (m: m != "") (
    map lib.strings.trim (lib.splitString "," pCfg.hwmonSensorModules)
  );

  isDefaultSteelLegend =
    pCfg.fanStudioBoardVendor == "ASRock"
    && pCfg.fanStudioBoardName == "B550M Steel Legend";

  builtinProfileFile = ../../../restore/fan-studio/profiles.json;
  useCustomProfileFile = pCfg.fanStudioProfileFile != "";
  profilePath = if useCustomProfileFile then pCfg.fanStudioProfileFile else "${builtinProfileFile}";
  hasProfileArg = pCfg.fanStudioProfile != "";

  limitsFile = pkgs.writeText "fan-studio-limits.json" (builtins.toJSON (
    if isDefaultSteelLegend then
      { "nct6798-964fb5fa49f4d982-pwm4" = 50; }
    else
      { }
  ));

  needBoardGuard = pCfg.fanStudioBoardVendor != "" || pCfg.fanStudioBoardName != "";
  boardCheck = pkgs.writeShellScript "fan-studio-board-check" ''
    set -eu
    want_vendor=${lib.escapeShellArg pCfg.fanStudioBoardVendor}
    want_board=${lib.escapeShellArg pCfg.fanStudioBoardName}
    if [ -n "$want_vendor" ]; then
      [ -r /sys/class/dmi/id/board_vendor ] || exit 1
      read -r fan_board_vendor < /sys/class/dmi/id/board_vendor
      [ "$fan_board_vendor" = "$want_vendor" ] || exit 1
    fi
    if [ -n "$want_board" ]; then
      [ -r /sys/class/dmi/id/board_name ] || exit 1
      read -r fan_board_name < /sys/class/dmi/id/board_name
      [ "$fan_board_name" = "$want_board" ] || exit 1
    fi
  '';

  startScript = pkgs.writeShellScript "fan-studio-start" ''
    set -eu
    args=(--limits-file /etc/fan-studio/limits.json --allowed-user ${lib.escapeShellArg ringoInstall.userName})
    profile_file=${lib.escapeShellArg profilePath}
    profile_name=${lib.escapeShellArg pCfg.fanStudioProfile}
    if [ -n "$profile_name" ] && [ -r "$profile_file" ]; then
      if ${pkgs.jq}/bin/jq -e --arg name "$profile_name" '(.[$name] != null) or ((.profiles // {})[$name] != null)' "$profile_file" >/dev/null 2>&1; then
        args+=(--profile-file "$profile_file" --profile "$profile_name")
      fi
    fi
    exec ${package}/bin/fan-studio-daemon "''${args[@]}"
  '';
in
lib.mkIf (sp.features.peripheralsAndCooling && (pCfg.fanStudioEnable || sensorModules != [ ])) (lib.mkMerge [
  {
    boot.kernelModules = sensorModules;
  }

  (lib.mkIf pCfg.fanStudioEnable {
    environment.etc."fan-studio/profiles.json" = lib.mkIf (!useCustomProfileFile) {
      source = builtinProfileFile;
      mode = "0444";
    };

    environment.etc."fan-studio/limits.json" = {
      source = limitsFile;
      mode = "0444";
    };

    systemd.services.fan-studio = {
      description = "Fan Studio Daemon";
      wantedBy = [ "multi-user.target" ];
      after = [ "systemd-modules-load.service" ];
      restartTriggers =
        [ limitsFile startScript ]
        ++ lib.optionals (!useCustomProfileFile && hasProfileArg) [ builtinProfileFile ];

      serviceConfig = {
        Type = "notify";
        NotifyAccess = "main";
        ExecStart = "${startScript}";
        ExecStopPost = "${package}/bin/fan-studio-daemon --limits-file /etc/fan-studio/limits.json --recover";
        Restart = "on-failure";
        RestartSec = 2;
        TimeoutStartSec = 45;
        TimeoutStopSec = 8;
        RuntimeDirectory = "fan-studio";
        RuntimeDirectoryMode = "0750";
        StateDirectory = "fan-studio";
        StateDirectoryMode = "0700";
        UMask = "0077";
        Group = "wheel";
        NoNewPrivileges = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        ProtectKernelTunables = true;
        ProtectKernelModules = true;
        ProtectControlGroups = true;
        PrivateTmp = true;
        RestrictAddressFamilies = [ "AF_UNIX" ];
        CapabilityBoundingSet = "";
        ReadWritePaths = [ "/sys/devices" "/var/lib/fan-studio" "/run/fan-studio" ];
      } // lib.optionalAttrs needBoardGuard {
        ExecCondition = "${boardCheck}";
      };
    };
  })
])
