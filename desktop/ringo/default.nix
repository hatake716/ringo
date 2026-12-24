# desktop/ringo/default.nix — Ringo デスクトップ環境の統一エントリポイント。
#
# 旧 desktop/{gnome.nix,gnome51.nix,macos-theme.nix,qt-theme.nix,greeter-units.nix}
# および Pulsar 系拡張を 1 つのデスクトップ環境「Ringo」へ統合したもの。
#   ./core/         フォーク・内製化済みコア基盤・tuigreet ログイン・Ringo セッション・コアパッチ
#   ./shell/        純 Rust コンポジタ/UI (ringo-shell-rs)・共通契約 (ringo-common)・hotpath・relays・tools
#   ./extensions/   統一 19 拡張 (*@ringo.local、JS 拡張 + Rust 拡張ワークスペース)
#   ./apps/         統合デスクトップアプリ群 & 資産 (Files(RS)・Spotlight・GTK4 アプリ・ミュージック等)
#   ./modules/      統合アプリ・起動画面・トレイ・連係・ファン制御の NixOS モジュール
#   ./ui/           テーマ・アイコン・壁紙・フォント・dconf・適用/移行スクリプト
#   ./themes/       GTK3/4・Shell・Files(RS)・App Store・fcitx5・KDE・Plymouth 資産

{ config, lib, pkgs, ringoInstall ? { xkbLayout = "jp"; }, ... }:

let
  sp = config.ringo.spMode or { };
  gpuCfg = (sp.settings or { }).amdDualGpu or { };
  pinChromeGpu =
    ((sp.features or { }).amdDualGpu or false)
    && (gpuCfg.dualGpuEnable or false)
    && ((gpuCfg.displayGpuPci or "") != "");
  chromeRenderNode =
    if pinChromeGpu then "/dev/dri/by-path/pci-${gpuCfg.displayGpuPci}-render" else null;

  apps = import ./ui/apps.nix { inherit pkgs; };
  icons = import ./ui/settings-icons.nix { inherit lib pkgs; };
  assets = import ./ui/theme-assets.nix { inherit pkgs chromeRenderNode; };
  fontcfg = import ./ui/fontconfig.nix { inherit pkgs; };

  desktopSettings = import ./ui/dconf-settings.nix {
    inherit lib;
    inherit (apps) spotlight macosTrayIcon;
  };
  defaultOnlySettings = import ./ui/dconf-defaults.nix {
    inherit lib;
    xkbLayout = ringoInstall.xkbLayout;
  };

  applied = import ./ui/apply.nix {
    inherit lib pkgs desktopSettings apps assets fontcfg;
  };

  inherit (apps)
    aboutThisComputer ibmPlexSansJP
    macosDarkTrayIcons spotlight systemSettings;
  inherit (icons) ringoSettingsIcons;
  inherit (assets) fcitxRingoTheme;
  inherit (fontcfg) freetypeProperties macosFontconfigRules;
  inherit (applied) applySettings settingsFile;

  filesRs = pkgs.localPackages.ringo-files-rs;
in
{
  imports = [
    ./core
    ./ui/qt-theme.nix
    ./modules
  ];

  services.desktopManager.ringo.enable = true;

  nixpkgs.overlays = [
    (_final: prev: {
      whitesur-icon-theme = prev.whitesur-icon-theme.override {
        boldPanelIcons = true;
      };

      librepods = prev.librepods.overrideAttrs (old: {
        postPatch = (old.postPatch or "") + ''
          cp ${./themes/librepods.svg} assets/librepods.svg
          ${prev.buildPackages.librsvg}/bin/rsvg-convert -w 512 -h 512 \
            -o assets/airpods.png assets/librepods.svg
        '';
      });
    })
  ];

  environment.systemPackages = [
    filesRs
    aboutThisComputer
    applySettings
    fcitxRingoTheme
    pkgs.localPackages.ringo-schemas
    ringoSettingsIcons
    systemSettings
    macosDarkTrayIcons
    spotlight
    pkgs.whitesur-cursors
    pkgs.whitesur-gtk-theme
    pkgs.whitesur-icon-theme
  ]
  ++ assets.appearancePackages;

  fonts.fontconfig = {
    defaultFonts = {
      monospace = [ "Fira Mono" "Migu 1M" ];
      sansSerif = [ "Geist" "IBM Plex Sans JP" "Noto Sans CJK JP" ];
    };
    localConf = ''
      <?xml version="1.0"?>
      <!DOCTYPE fontconfig SYSTEM "urn:fontconfig:fonts.dtd">
      <fontconfig>
        ${macosFontconfigRules}
      </fontconfig>
    '';
    antialias = true;
    hinting.enable = true;
    hinting.style = "slight";
    subpixel.rgba = "none";
    subpixel.lcdfilter = "none";
  };

  environment.sessionVariables.FREETYPE_PROPERTIES = freetypeProperties;
  fonts.packages = [
    pkgs.fira-mono
    pkgs.geist-font
    ibmPlexSansJP
  ];

  fileSystems."/usr/share/icons" = {
    device = "/run/current-system/sw/share/icons";
    fsType = "fuse.bindfs";
    options = [ "ro" "resolve-symlinks" "x-gvfs-hide" "nofail" ];
  };
  fileSystems."/usr/share/themes" = {
    device = "/run/current-system/sw/share/themes";
    fsType = "fuse.bindfs";
    options = [ "ro" "resolve-symlinks" "x-gvfs-hide" "nofail" ];
  };

  programs.dconf.profiles.user.databases = lib.mkBefore [
    { settings = lib.recursiveUpdate defaultOnlySettings desktopSettings; }
  ];

  environment.etc."xdg/ringo-desktop.ini".source = settingsFile;

  systemd.user.services.ringo-desktop-settings = {
    description = "Apply Ringo desktop settings and run one-time migration";
    after = [ "graphical-session.target" ];
    partOf = [ "graphical-session.target" ];
    wantedBy = [ "graphical-session.target" ];
    serviceConfig = {
      Type = "oneshot";
      ExecStart = lib.getExe applySettings;
      RemainAfterExit = true;
    };
  };
}
