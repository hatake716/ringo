# desktop/macos/apps.nix — macOS 風デスクトップを構成する自作アプリ群。
#
# desktop/ringo/default.nix (唯一のモジュール) から純粋な式として import される。
# ここは let 束縛の置き場であり、NixOS オプションは一切定義しない。
{ pkgs }:

let
  # メニューバーのトレイの記号 (../themes/tray-icons)。束縛の名前はダーク
  # 専用だった頃のまま (desktop/ringo/default.nix が参照している)。中身は
  # 2026-09-27 から symbolic で、St がライト・ダークどちらでも #panel の
  # 文字色で塗る (desktop/ringo/docs/APPEARANCE.md 3・5 節)。
  macosDarkTrayIcons = pkgs.callPackage ../themes/tray-icons { };

  # appindicator の custom-icons に渡す絶対パス。名前で渡すと、Dropbox の
  # ように自前の IconThemePath を持つアプリではその中しか探されない
  # (appindicator v66 appIndicator.js:1340-1375)。
  #
  # 無い名前 (ライトモード以前の <名前>-dark など) を渡したら評価の時点で
  # 止める。ファイルが無いと appindicator はアプリ自前の記号へ黙って戻る
  # だけで、見た目でしか気づけない。
  macosTrayIcon = name:
    if builtins.elem name macosDarkTrayIcons.iconNames then
      "${macosDarkTrayIcons}/share/icons/hicolor/scalable/status/${name}.svg"
    else
      throw "macosTrayIcon: ${name} は desktop/themes/tray-icons に無い (あるのは ${builtins.concatStringsSep ", " macosDarkTrayIcons.iconNames})";

  ibmPlexSansJP = pkgs.ibm-plex.override { families = [ "sans-jp" ]; };

  # Nix-Spotlight — macOS の Spotlight にあたる検索。GNOME Shell の Overview
  # 検索と同じ D-Bus 検索プロバイダーを使い、それを Overview の外から呼べる
  # オーバーレイにしたもの (Rust 版: ../apps/spotlight-rs)。
  #
  # 見た目と呼び出し方 (Liquid Glass 調のパネル、Super + Space) が macOS 風
  # デスクトップの一部なので、外観を司るこのファイルが所有する。この import を
  # 外せば素の GNOME の Overview 検索だけが残る。
  spotlight = pkgs.localPackages.spotlight-rs;
  spotlightShortcutPath =
    "/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/spotlight/";
  spotlightSearchShortcutPath =
    "/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/spotlight-search/";
  spotlightAppsShortcutPath =
    "/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/spotlight-apps/";

  # 「このコンピュータについて」(macOS の「この Mac について」)。パネル左端の
  #  メニュー (nixos-panel-button 拡張) が desktop ID で探して開く。
  # ランチャーには出さない (NoDisplay)。
  aboutThisComputer = pkgs.localPackages.about-this-computer-rs;

  # macOS 風のシステム設定。GNOME 設定はランチャーから
  # 隠し、日常の操作はこちらで行う。dconf で扱えない項目 (画面・Wi-Fi・
  # プリンターなど) はこのアプリから GNOME 設定の該当パネルを開く。
  systemSettings = pkgs.localPackages.system-settings-rs;
in
{
  inherit macosDarkTrayIcons macosTrayIcon ibmPlexSansJP;
  inherit spotlight spotlightShortcutPath spotlightSearchShortcutPath spotlightAppsShortcutPath;
  inherit systemSettings;
  inherit aboutThisComputer;
}
