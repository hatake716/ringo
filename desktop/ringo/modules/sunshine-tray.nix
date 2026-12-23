# Sunshine の起動設定をログインごとに復元し、配信停止中もトレイから操作する。
{ config, lib, pkgs, ... }:

let
  marker = "sunshine/streaming-enabled";
  webPort = config.services.sunshine.settings.port + 1;
  control = pkgs.writeShellApplication {
    name = "sunshine-control";
    runtimeInputs = [ pkgs.coreutils pkgs.systemd pkgs.util-linux ];
    text = ''
      marker="''${XDG_CONFIG_HOME:-$HOME/.config}/${marker}"
      exec 9>"$XDG_RUNTIME_DIR/sunshine-control.lock"
      flock 9
      case "''${1:-}" in
        on)
          mkdir -p "$(dirname "$marker")"
          touch "$marker"
          if ! (systemctl --user reset-failed sunshine.service && systemctl --user start sunshine.service); then
            rm -f "$marker"
            exit 1
          fi
          ;;
        off)
          rm -f "$marker"
          systemctl --user stop sunshine.service
          ;;
        *) echo "usage: sunshine-control on|off" >&2; exit 2 ;;
      esac
    '';
  };

  # GNOME のアプリ一覧・端末起動アクションも同じサービスを使う。
  launcher = pkgs.runCommand "sunshine-managed-launchers" { } ''
    dest="$out/share/applications"
    mkdir -p "$dest"
    apps="${config.services.sunshine.package}/share/applications"
    name=dev.lizardbyte.app.Sunshine
    substitute "$apps/$name.desktop" "$dest/$name.desktop" \
      --replace-fail 'Exec=sunshine' 'Exec=${lib.getExe control} on' \
      --replace-fail "Exec=gio launch $apps/$name.terminal.desktop" \
                     "Exec=${pkgs.gtk3}/bin/gtk-launch $name.terminal"
    substitute "$apps/$name.terminal.desktop" "$dest/$name.terminal.desktop" \
      --replace-fail 'Exec=sunshine' \
        'Exec=${pkgs.runtimeShell} -c "${lib.getExe control} on && exec ${pkgs.systemd}/bin/journalctl --user -fu sunshine.service"'
  '';
  tray = pkgs.localPackages.services-rs;
in
{
  config = lib.mkIf config.services.sunshine.enable {
    environment.systemPackages = [ control (lib.hiPrio launcher) ];
    systemd.user.services.sunshine.wantedBy = [ "graphical-session.target" ];
    systemd.user.services.sunshine.unitConfig.ConditionPathExists = "%E/${marker}";
    systemd.user.services.sunshine-tray = lib.mkIf config.ringo.spMode.settings.sunshine.trayEnable {
      description = "Sunshine streaming control";
      wantedBy = [ "graphical-session.target" ];
      partOf = [ "graphical-session.target" ];
      after = [ "graphical-session.target" ];
      # 管理画面はユーザーのブラウザーで開くため、セッションの PATH を継承する。
      environment.PATH = lib.mkForce null;
      serviceConfig = {
        ExecStart = "${tray}/bin/sunshine-tray ${lib.getExe control} ${marker} https://localhost:${toString webPort}/";
        Restart = "on-failure";
        RestartSec = "3s";
      };
    };
  };
}
