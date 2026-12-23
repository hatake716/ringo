# desktop/macos/settings-icons.nix — 設定アプリのサイドバーに並べるアイコン。
#
# id は設定アプリ (pkgs/system-settings-rs.nix) の schema.rs が名前で参照する
# 契約。実体は WhiteSur の macOS 風アイコン。
{ lib, pkgs }:

let
  whiteSurSettingsIcon =
    name: "${pkgs.whitesur-icon-theme}/share/icons/WhiteSur/apps/scalable/${name}.svg";

  wifiSettingsIcon = pkgs.writeText "macos-settings-wifi.svg" (
    builtins.readFile ../themes/settings-icons/wifi.svg
  );

  mobileNetworkSettingsIcon = pkgs.writeText "macos-settings-mobile-network.svg" (
    builtins.readFile ../themes/settings-icons/mobile-network.svg
  );

  # 設定アプリ (別リポジトリ) のサイドバーに並べるアイコン。
  #
  # 名前で参照されるので、id を変えると向こうの schema.rs が拾えなくなる。
  # 実体は WhiteSur の macOS 風アイコン。
  #
  # symbolic な名前を避けているのは、GTK がその名前のアイコンを単色へ
  # 塗り替えてしまい、元が多色でも色が落ちるため。
  settingsPanelIcons = [
    {
      id = "applications";
      source = whiteSurSettingsIcon "cs-default-applications";
    }
    {
      id = "background";
      source = whiteSurSettingsIcon "cs-backgrounds";
    }
    {
      id = "bluetooth";
      source = whiteSurSettingsIcon "cs-bluetooth";
    }
    {
      id = "color";
      source = whiteSurSettingsIcon "cs-color";
    }
    {
      id = "display";
      source = whiteSurSettingsIcon "cs-display";
    }
    {
      id = "keyboard";
      source = whiteSurSettingsIcon "cs-keyboard";
    }
    {
      id = "mouse";
      source = whiteSurSettingsIcon "cs-mouse";
    }
    {
      id = "multitasking";
      source = whiteSurSettingsIcon "cs-windows";
    }
    {
      id = "network";
      source = whiteSurSettingsIcon "cs-network";
    }
    {
      id = "wifi";
      source = wifiSettingsIcon;
    }
    {
      id = "notifications";
      source = whiteSurSettingsIcon "cs-notifications";
    }
    {
      id = "online-accounts";
      source = whiteSurSettingsIcon "cs-online-accounts";
    }
    {
      id = "power";
      source = whiteSurSettingsIcon "cs-power";
    }
    {
      id = "printers";
      source = whiteSurSettingsIcon "cs-printer";
    }
    {
      id = "privacy";
      source = whiteSurSettingsIcon "cs-privacy";
    }
    {
      id = "search";
      source = whiteSurSettingsIcon "preferences-desktop-search";
    }
    {
      id = "sharing";
      source = whiteSurSettingsIcon "preferences-system-sharing";
    }
    {
      id = "sound";
      source = whiteSurSettingsIcon "cs-sound";
    }
    {
      id = "about";
      source = whiteSurSettingsIcon "gnome-info";
    }
    {
      id = "datetime";
      source = whiteSurSettingsIcon "cs-date-time";
    }
    {
      id = "system";
      source = whiteSurSettingsIcon "preferences-system";
    }
    {
      id = "software-update";
      source = whiteSurSettingsIcon "system-software-update";
    }
    {
      id = "region";
      source = whiteSurSettingsIcon "cs-region";
    }
    {
      id = "users";
      source = whiteSurSettingsIcon "cs-user-accounts";
    }
    {
      id = "accessibility";
      source = whiteSurSettingsIcon "preferences-desktop-accessibility";
    }
    {
      id = "wacom";
      source = whiteSurSettingsIcon "cs-tablet";
    }
    {
      id = "wellbeing";
      source = whiteSurSettingsIcon "dev.Cogitri.Health";
    }
    {
      id = "mobile-network";
      source = mobileNetworkSettingsIcon;
    }
  ];

  ringoSettingsIcons = pkgs.runCommand "ringo-settings-panel-icons" { } ''
    set -euo pipefail

    icon_dir="$out/share/icons/hicolor/scalable/apps"
    mkdir -p "$icon_dir"

    ${lib.concatMapStringsSep "\n" (panel: ''
      test -f ${lib.escapeShellArg panel.source}
      install -m 0644 ${lib.escapeShellArg panel.source} \
        "$icon_dir/ringo-settings-${panel.id}.svg"
    '') settingsPanelIcons}

    icon_count="$(find "$icon_dir" -maxdepth 1 -type f -name 'ringo-settings-*.svg' | wc -l)"
    test "$icon_count" -eq ${toString (builtins.length settingsPanelIcons)}
  '';
in
{
  inherit ringoSettingsIcons;
}
