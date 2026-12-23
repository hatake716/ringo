# modules/flatpak.nix — Flatpak アプリの一覧と、両インストール先の同期方針。
# 既定 (8 GB ノート): 軽量な日常アプリのみ。
# SP モードの各フラグで Dropbox / LocalSend / 制作・開発・ゲームアプリ群を追加する。
{ config, lib, pkgs, ringoInstall, ... }:
let
  sp = config.ringo.spMode;
  heavy = sp.features.heavyFlatpakApps;
  heavyCfg = sp.settings.heavyFlatpakApps;
  gpuCfg = sp.settings.amdDualGpu;
  pinGpu = sp.features.amdDualGpu && gpuCfg.dualGpuEnable && gpuCfg.displayGpuPci != "" && heavy && heavyCfg.pinRenderNode;
  displayNode = "/dev/dri/by-path/pci-${gpuCfg.displayGpuPci}-render";

  appEnabled = id: catFlag:
    heavy && (if builtins.hasAttr id heavyCfg.apps then heavyCfg.apps.${id} else catFlag);

  baseUserApps = [
    "com.github.jeromerobert.pdfarranger"    # PDF Arranger (PDF ページ操作)
    "com.github.xournalpp.xournalpp"         # Xournal++ (PDF 注釈・手書き)
    "com.google.Chrome"                      # Google Chrome
    "org.kde.ark"                            # Ark (アーカイブマネージャー)
    "org.libreoffice.LibreOffice"            # LibreOffice
    "org.videolan.VLC"                       # VLC
  ];

  creativeUserApps = [
    "com.obsproject.Studio"                  # OBS Studio
    "fr.handbrake.ghb"                       # HandBrake (動画変換)
    "org.audacityteam.Audacity"              # Audacity
    "org.blender.Blender"                    # Blender
    "org.freecad.FreeCAD"                    # FreeCAD
    "org.gimp.GIMP"                          # GIMP
    "org.kde.kdenlive"                       # Kdenlive
    "org.kde.krita"                          # Krita
  ];

  creativeSystemApps = [
    "com.xnview.XnConvert"
    "org.musescore.MuseScore"
  ];

  devGameUserApps = [
    "com.adobe.Reader"                       # Adobe Reader
    "com.discordapp.Discord"                 # Discord
    "com.google.AndroidStudio"               # Android Studio
    "com.mojang.Minecraft"                   # Minecraft
    "com.moonlight_stream.Moonlight"         # Moonlight (ゲームストリーミング受信)
    "com.spotify.Client"                     # Spotify デスクトップアプリ
    "com.tradingview.tradingview"            # TradingView
    "com.usebottles.bottles"                 # Bottles (Wine 管理)
    "com.vscodium.codium"                    # VSCodium
    "io.gitlab.adhami3310.Impression"        # Impression (Linux / Windows 起動 USB 作成)
    "io.gitlab.ilshat_apps.gitpulsar"        # Gitpulsar
    "md.obsidian.Obsidian"                   # Obsidian
    "net.davidotek.pupgui2"                  # ProtonUp-Qt
    "net.retrodeck.retrodeck"                # RetroDECK
    "org.mozilla.thunderbird"                # Thunderbird
    "org.remmina.Remmina"                    # Remmina (リモートデスクトップ)
  ];

  enabledCreativeUserApps = builtins.filter (id: appEnabled id heavyCfg.includeCreativeSuite) creativeUserApps;
  enabledCreativeSystemApps = builtins.filter (id: appEnabled id heavyCfg.includeCreativeSuite) creativeSystemApps;
  enabledDevGameUserApps = builtins.filter (id: appEnabled id heavyCfg.includeDevAndGameApps) devGameUserApps;

  userApps =
    baseUserApps
    ++ lib.optionals sp.features.dropbox [ "com.dropbox.Client" ]
    ++ lib.optionals sp.features.androidContinuity [ "org.localsend.localsend_app" ]
    ++ enabledCreativeUserApps
    ++ enabledDevGameUserApps;

  systemApps =
    [ "org.adishatz.Screenshot" ]
    ++ enabledCreativeSystemApps;

  common = {
    remotes = [ {
      name = "flathub";
      location = "https://dl.flathub.org/repo/flathub.flatpakrepo";
    } ];
    uninstallUnmanaged = true;
    update = {
      onActivation = false;
      auto = { enable = true; onCalendar = "daily"; };
    };
  };

  asusRenderFlag = "--render-node-override=${displayNode}";

  chromiumFlagFiles = lib.filterAttrs (app: _: appEnabled app heavyCfg.includeDevAndGameApps) {
    "com.discordapp.Discord" = "discord-flags.conf";
    "com.spotify.Client" = "spotify-flags.conf";
    "md.obsidian.Obsidian" = "obsidian/user-flags.conf";
  };

  chromiumExecApps = builtins.filter (app: appEnabled app heavyCfg.includeDevAndGameApps) [
    "com.tradingview.tradingview"
  ];
  hasChromiumRenderPins = (chromiumFlagFiles != { }) || (chromiumExecApps != [ ]);

  renderNodeSetup = pkgs.writeShellScript "flatpak-chromium-render-node" ''
    set -eu
    PATH=${lib.makeBinPath [ pkgs.coreutils pkgs.gnugrep pkgs.gnused ]}
    flag='${asusRenderFlag}'

    ensure_flag() {
      file="$HOME/.var/app/$1/config/$2"
      if grep -qxF -- "$flag" "$file" 2>/dev/null; then return 0; fi
      mkdir -p "$(dirname "$file")"
      if [ -s "$file" ] && [ -n "$(tail -c1 "$file")" ]; then echo >> "$file"; fi
      printf '%s\n' "$flag" >> "$file"
    }

    override_exec() {
      exported="$HOME/.local/share/flatpak/exports/share/applications/$1.desktop"
      override="$HOME/.local/share/applications/$1.desktop"
      marker='X-NixOS-Render-Node-Override=true'
      if [ -f "$exported" ]; then
        if [ ! -e "$override" ] || grep -qxF "$marker" "$override"; then
          mkdir -p "$(dirname "$override")"
          sed -E -e "s|^(Exec=.* $1)( .*)?\$|\\1 $flag\\2|" \
                 -e "s|^\\[Desktop Entry\\]\$|&\\n$marker|" "$exported" > "$override.tmp"
          mv "$override.tmp" "$override"
        fi
      elif [ -f "$override" ] && grep -qxF "$marker" "$override"; then
        rm -f "$override"
      fi
    }

    ${lib.concatStrings (lib.mapAttrsToList (app: rel: "ensure_flag '${app}' '${rel}'\n") chromiumFlagFiles)}
    ${lib.concatMapStrings (app: "override_exec '${app}'\n") chromiumExecApps}
  '';
in
{
  assertions = [ {
    assertion = builtins.length (lib.unique (userApps ++ systemApps))
      == builtins.length (userApps ++ systemApps);
    message = "Flatpak アプリは user / system のどちらか一方へ一度だけ宣言してください。";
  } ];

  services.flatpak = common // {
    enable = true;
    packages = systemApps;
    uninstallUnused = false;
  };

  home-manager.users.${ringoInstall.userName} = {
    services.flatpak = common // {
      packages = userApps;
      overrides.settings = lib.mkMerge [
        (lib.mkIf (appEnabled "com.google.AndroidStudio" heavyCfg.includeDevAndGameApps && (config.fileSystems ? "/mnt/backup")) {
          "com.google.AndroidStudio".Context.filesystems = [ "/mnt/backup/android-development" ];
        })
        (lib.mkIf (pinGpu && appEnabled "com.vscodium.codium" heavyCfg.includeDevAndGameApps) {
          "com.vscodium.codium".Environment.EDITOR_RUNTIME_ARGS = asusRenderFlag;
        })
      ];
      uninstallUnused = true;
    };

    home.activation.flatpakChromiumRenderNode =
      lib.mkIf (pinGpu && hasChromiumRenderPins) {
        after = [ "writeBoundary" ];
        before = [ ];
        data = "run ${renderNodeSetup}";
      };
  };
}
