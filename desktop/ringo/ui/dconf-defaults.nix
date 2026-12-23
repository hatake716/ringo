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

  # 外観で変わる名前 (desktop/ringo/docs/APPEARANCE.md §4)。既定はダークの名前にして
  # おく。2026-09-27 以前はダーク固定で、利用者の今の見た目がダークのため。
  # 実行中は macos-desktop 拡張の lib/appearance.js が color-scheme に合わせて
  # 書き換える (ライトは Ringo-Light / Ringo-Icons-Light)。
  #
  # 2026-09-27 まで desktopSettings が毎回書いていた gtk-theme='WhiteSur-Dark'
  # は利用者のデータベースに残っているので、apply-ringo-desktop (./apply.nix)
  # がその値のときだけ消し、ここの既定値が効くようにする。
  "org/gnome/desktop/interface" = {
    color-scheme = "prefer-dark";
    gtk-theme = "Ringo-Dark";
    icon-theme = "Ringo-Icons-Dark";

    # バッテリー (UPS を含む) があるとき、メニューバーの電池の記号の横に
    # 残量を数字で出す (2026-09-30 の依頼)。GNOME の既定は false。
    # バッテリーが無い機体では Shell が電池の代わりに電源の記号を出し、
    # 数字は出さない (gnome-shell 50.4 js/ui/status/system.js の
    # Indicator._sync) ので、この機体 (デスクトップ) の見た目は変わらない。
    # 設定アプリの「バッテリー残量を数字で表示」(schema.rs) が同じキーを
    # 書くので desktopSettings には置かない (./apply.nix の衝突の検査)。
    show-battery-percentage = true;
  };

  # Ringo の既定外観 (ダークモード・外観の透明度 50% = 0.5・Dock アイコン拡大率 2.5)。
  # システムの dconf 既定層にのみ置くため、設定アプリで変更すれば利用者の値が優先される。
  "org/ringo/shell/extensions/desktop" = {
    appearance-auto = false;
    dock-magnification-scale = 2.5;
    glass-tint = 0.5;
  };
  "org/ringo/shell/extensions/dock" = {
    dock-magnification = true;
    magnification-size-factor = 2.5;
  };
  "org/ringo/shell/extensions/liquid-glass" = {
    dock-tint-strength = 0.5;
    menu-tint-strength = 0.5;
    panel-menu-tint-strength = 0.5;
    notification-tint-strength = 0.5;
    quick-settings-tint-strength = 0.5;
    osd-tint-strength = 0.5;
    application-tint-strength = 0.5;
    desktop-menu-tint-strength = 0.5;
    top-bar-tint-strength = 0.5;
    desktop-widget-tint-strength = 0.5;
    launcher-tint-strength = 0.5;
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
