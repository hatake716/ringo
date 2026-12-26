# modules/locale.nix — 日本語環境: ロケール・タイムゾーン・キーボード・日本語入力。

{ lib, pkgs, ringoInstall, ... }:

let
  fcitxDefaultIm =
    if ringoInstall.language == "ja" then "mozc"
    else "keyboard-${ringoInstall.xkbLayout}";
in
{
  # 旧: Qt6.12 UIC の :: 問題への自作オーバーレイは、mozc 3.35.6354 (上流修正
  # google/mozc#1594 / commit 29c082a) に取り込まれたため削除した。
  # nixpkgs の mozc postPatch は cd src 後に走るため、この種の追加 patch は
  # src/ 付きのパスだと二重に src/src/ になって失敗する。

  time.timeZone = ringoInstall.timeZone;

  i18n.defaultLocale = ringoInstall.defaultLocale;
  i18n.supportedLocales = ringoInstall.supportedLocales;
  i18n.extraLocaleSettings = {
    LC_ADDRESS = ringoInstall.regionLocale;
    LC_IDENTIFICATION = ringoInstall.regionLocale;
    LC_MEASUREMENT = ringoInstall.regionLocale;
    LC_MONETARY = ringoInstall.regionLocale;
    LC_NAME = ringoInstall.regionLocale;
    LC_NUMERIC = ringoInstall.regionLocale;
    LC_PAPER = ringoInstall.regionLocale;
    LC_TELEPHONE = ringoInstall.regionLocale;
    LC_TIME = ringoInstall.regionLocale;
  };

  # 物理キーボード配列 (既定は日本語 106 配列、インストーラーで jp / us 選択可)。
  services.xserver.xkb.layout = ringoInstall.xkbLayout;
  services.xserver.xkb.model = ringoInstall.xkbModel;

  # 新規インストール機では Fcitx5 初回起動時に既定キーボード配列が US へ
  # 強制上書きされるのを防ぐため、選択配列に合わせた既定プロファイルを配布する。
  environment.etc."xdg/fcitx5/profile" = lib.mkIf ringoInstall.isInstalledHost {
    text = ''
      [Groups/0]
      Name=Default
      Default Layout=${ringoInstall.xkbLayout}
      DefaultIM=${fcitxDefaultIm}

      [Groups/0/Items/0]
      Name=keyboard-${ringoInstall.xkbLayout}
      Layout=

      [Groups/0/Items/1]
      Name=mozc
      Layout=${ringoInstall.xkbLayout}

      [GroupOrder]
      0=Default
    '';
  };

  # Wayland + GTK_IM_MODULE / QT_IM_MODULE 併用時の Fcitx5 自己診断通知
  # (wayland-diagnose-*) を初回ログイン時から非表示にする。
  environment.etc."xdg/fcitx5/conf/notifications.conf".text = ''
    [HiddenNotifications]
    0=wayland-diagnose-kde
    1=wayland-diagnose-other
    2=wayland-diagnose-gnome
  '';

  ## ---- 日本語入力 (Fcitx5 + Mozc) ----------------------------------------

  i18n.inputMethod = {
    enable = true;
    type = "fcitx5";
    fcitx5.waylandFrontend = true;
    fcitx5.addons = [
      pkgs.fcitx5-gtk
      pkgs.fcitx5-mozc
    ];
  };

  # XWayland 上のアプリや Qt アプリにも Fcitx を使わせる。
  # XMODIFIERS は値先頭の @ を pam_env (/etc/pam/environment) が展開変数と誤認して
  # 毎回警告を出すため environment.variables に置き、systemd --user は home.nix で補う。
  environment.variables = {
    XMODIFIERS = "@im=fcitx";
  };

  environment.sessionVariables = {
    GTK_IM_MODULE = "fcitx";
    QT_IM_MODULE = "fcitx";
  };
}
