# desktop/ringo/modules/tour.nix — 初回グラフィカルログイン時に Ringo ツアーガイドを自動起動する。
#
# - `~/.local/state/ringo-tour/completed` が未作成のときだけ自動起動する（完了後は再表示しない）。
# - 完了後も Spotlight やアプリ一覧の「Ringo ツアーガイド」からいつでも再起動できる。
# - `graphical-session.target` の wantedBy により、`greeter-units.nix` が自動的に
#   `ConditionUser=!@system` を付与するため、tuigreet ログイン画面では起動しない。
{ pkgs, ... }:

let
  launcher = pkgs.writeShellScript "ringo-tour-firstboot" ''
    set -eu
    # コンポジタ・メニューバー・Dock の初期描画が落ち着いてから表示する
    sleep 1
    exec ${pkgs.localPackages.ringo-tour-rs}/bin/ringo-tour --first-boot
  '';
in
{
  systemd.user.services.ringo-tour-firstboot = {
    description = "Ringo OS 初回起動ツアーガイド";
    partOf = [ "graphical-session.target" ];
    after = [ "graphical-session.target" "ringo-session.target" ];
    wantedBy = [ "graphical-session.target" ];
    unitConfig = {
      ConditionPathExists = "!%h/.local/state/ringo-tour/completed";
    };
    serviceConfig = {
      Type = "simple";
      ExecStart = "${launcher}";
      Restart = "no";
      Slice = "app.slice";
    };
  };
}
