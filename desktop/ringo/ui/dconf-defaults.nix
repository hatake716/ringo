# desktop/ringo/ui/dconf-defaults.nix — システムの dconf データベースにだけ置く既定値。
#
# desktopSettings (./dconf-settings.nix) はログインのたびに dconf load で
# 流し込まれるので、実行中に変わる値を置くと次のログインで戻ってしまう。
# ここに置いた値は利用者のデータベースに値が無いときだけ効く (既定値)。
# 外観の切り替え (desktop/ringo/docs/APPEARANCE.md) で lib/appearance.js が書き換える
# gtk-theme・icon-theme などはこちら。
#
# desktop/macos-theme.nix が desktopSettings と重ねて
# programs.dconf.profiles.user.databases へ入れる。
{ lib, xkbLayout ? "jp" }:

let
  gv = lib.gvariant;
in
{
  "org/gnome/desktop/input-sources" = {
    sources = [ (gv.mkTuple [ "xkb" xkbLayout ]) ];
  };
  "org/gnome/desktop/background" = {
    picture-options = "zoom";
    picture-uri = "file:///run/current-system/sw/share/backgrounds/ringo-wallpapers/lofi-boy-landscape-3840x2160-15195.jpg";
    picture-uri-dark = "file:///run/current-system/sw/share/backgrounds/ringo-wallpapers/lofi-boy-landscape-3840x2160-15195.jpg";
  };
  "org/gnome/shell" = {
    favorite-apps = [
      "org.nixos.Spotlight.desktop"
      "org.ringo.Terminal.desktop"
      "org.nixos.SystemSettings.desktop"
      "io.github.hatake716.SystemManager.desktop"
      "org.ringo.FilesRs.desktop"
    ];
  };
  "org/gnome/desktop/peripherals/touchpad" = {
    natural-scroll = true;
    tap-to-click = true;
    two-finger-scrolling-enabled = true;
  };
  "org/gnome/desktop/sound".theme-name = "ringo";
  "org/ringo/shell/extensions/circle-to-search" = {
    ocr-languages = [ "jpn" "eng" ];
    shake-enabled = false; # Shaking locates the pointer. Print opens the screenshot UI.
  };
  "org/ringo/shell/extensions/global-menu".enable-fallback-menu = false;

  # ウィジェットへすぐ戻り、もう一度押して元のウィンドウを復元する。
  # Mutter の標準のデスクトップ表示を使い、既存の個人設定は上書きしない。
  "org/gnome/desktop/wm/keybindings" = {
    show-desktop = [ "<Super>d" ];
  };

  # 外観で変わる名前 (desktop/ringo/docs/APPEARANCE.md §4)。既定は現在の初期設定
  # (ダークモード・動的マルチカラー紫系・時刻24h・メニューバー側時計の秒/曜日オフ・
  # バッテリー残量数値オフ) にしておく。実行中は ringo-shell-ui / ringo-appearance-apply が
  # color-scheme やアクセントに合わせて書き換える。
  #
  # 2026-09-27 まで desktopSettings が毎回書いていた gtk-theme='WhiteSur-Dark'
  # は利用者のデータベースに残っているので、apply-ringo-desktop (./apply.nix)
  # がその値のときだけ消し、ここの既定値が効くようにする。
  "org/gnome/desktop/interface" = {
    accent-color = "purple";
    clock-format = "24h";
    clock-show-seconds = false;
    clock-show-weekday = false;
    color-scheme = "prefer-dark";
    gtk-theme = "Ringo-Dark";
    icon-theme = "Ringo-Icons-Dark";
    show-battery-percentage = false;
  };

  "org/gnome/mutter" = {
    edge-tiling = false;
  };

  # Ringo の既定外観 (ダークモード・マルチカラー・デフォルトアプリアイコン・デフォルト Liquid Glass ウィジェット・
  # 外観の透明度 61% = 0.61・Dock 常時表示・Dock アイコン拡大率 2.5・自動タイリング有効)。
  # multicolor-native-accent は初回起動時の Matugen 動的マルチカラー自動生成を
  # 確実に走らせるため意図的に未設定とする。
  # システムの dconf 既定層にのみ置くため、設定アプリで変更すれば利用者の値が優先される。
  "org/ringo/shell/extensions/desktop" = {
    accent-color-choice = "multicolor";
    app-icon-style = "default";
    appearance-auto = false;
    dock-autohide = false;
    dock-magnification-scale = 2.5;
    dock-visible = true;
    glass-tint = 0.61;
    tiling-window-mode = true;
    widget-style = "default";
  };
  "org/ringo/shell/extensions/desktop/widgets" = {
    auto-align = true;
    layout = ''[{"id":"world-clock-default","type":"world-clock","size":"medium","monitor":0,"x":0.0,"y":0.0},{"id":"clock-default","type":"clock","size":"small","monitor":0,"x":0.0,"y":0.23499361430395913},{"id":"calendar-default","type":"calendar","size":"small","monitor":0,"x":0.0,"y":0.46998722860791825},{"id":"weather-default","type":"weather","size":"small","monitor":0,"x":0.0,"y":0.7049808429118773},{"id":"app-launcher-default","type":"app-launcher","size":"custom","monitor":0,"x":1.0,"y":0.0,"width":756.0,"height":368.0}]'';
    stock-symbols = [ "^N225" "USDJPY=X" "BTC-JPY" ];
    ai-agents = [ "antigravity-gemini" "codex" "claude-code" "antigravity-3p" ];
    world-zones = [ "Asia/Tokyo" "Europe/London" "America/New_York" ];
  };
  "org/ringo/shell/extensions/dock" = {
    dock-fixed = true;
    dock-magnification = true;
    magnification-size-factor = 2.5;
    show-icons-notifications-counter = false;
  };
  "org/ringo/shell/extensions/liquid-glass" = {
    dock-tint-strength = 0.61;
    menu-tint-strength = 0.61;
    panel-menu-tint-strength = 0.61;
    notification-tint-strength = 0.61;
    quick-settings-tint-strength = 0.61;
    osd-tint-strength = 0.61;
    application-tint-strength = 0.61;
    desktop-menu-tint-strength = 0.61;
    top-bar-tint-strength = 0.61;
    desktop-widget-tint-strength = 0.61;
    launcher-tint-strength = 0.61;
  };

  # DING (デスクトップのアイコン、desktop/ringo/ui/extensions.nix の
  # desktopIcons) の既定値。ログインのたびに上書きする dconf-settings ではなく
  # ここに置くので、設定アプリで選び直せばその値が残る。
  #   start-corner=top-right  … macOS のように右端の列を上から下へ積み、
  #                             埋まったら 1 列左へ移る。
  #   keep-arranged=true      … 並べ順を保つ。
  #   arrangeorder=NAME       … 名前で並べる。
  #   show-home=false         … ホームのアイコンは出さない (macOS 風)。
  #   show-trash=false        … ゴミ箱も出さない。
  #   add-volumes-opposite=false … 外付けドライブを逆端に寄せず、同じ角から積む。
  "org/ringo/shell/extensions/desktop-icons" = {
    start-corner = "top-right";
    keep-arranged = true;
    arrangeorder = "NAME";
    show-home = false;
    show-trash = false;
    add-volumes-opposite = false;
  };
}
