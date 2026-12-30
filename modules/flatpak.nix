# modules/flatpak.nix — Flatpak アプリの一覧と、両インストール先の同期方針。
# 既定 (8 GB ノート): 軽量な日常アプリのみ。
# SP モードの各フラグで Dropbox / LocalSend / 制作・開発・ゲームアプリ群を追加する。
# さらに ringo.flatpak.manifestFile (/etc/nixos/flatpak-apps.json) から
# Ringo ソフトウェアストア経由の宣言的追加・除外・リモート設定を統合する。
{ config, lib, pkgs, ringoInstall, ... }:
let
  sp = config.ringo.spMode;
  cfg = config.ringo.flatpak;
  heavy = sp.features.heavyFlatpakApps;
  heavyCfg = sp.settings.heavyFlatpakApps;
  gpuCfg = sp.settings.amdDualGpu;
  pinGpu = sp.features.amdDualGpu && gpuCfg.dualGpuEnable && gpuCfg.displayGpuPci != "" && heavy && heavyCfg.pinRenderNode;
  displayNode = "/dev/dri/by-path/pci-${gpuCfg.displayGpuPci}-render";

  appEnabled = id: catFlag:
    heavy && (if builtins.hasAttr id heavyCfg.apps then heavyCfg.apps.${id} else catFlag);

  baseUserApps = [
    "com.adobe.Reader"                       # Adobe Reader (PDF 閲覧)
    "com.github.jeromerobert.pdfarranger"    # PDF Arranger (PDF ページ操作)
    "com.github.xournalpp.xournalpp"         # Xournal++ (PDF 注釈・手書き)
    "com.google.Chrome"                      # Google Chrome
    "md.obsidian.Obsidian"                   # Obsidian (Markdown ノート・ドキュメント)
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
    "net.davidotek.pupgui2"                  # ProtonUp-Qt
    "net.retrodeck.retrodeck"                # RetroDECK
    "org.mozilla.thunderbird"                # Thunderbird
    "org.remmina.Remmina"                    # Remmina (リモートデスクトップ)
  ];

  enabledCreativeUserApps = builtins.filter (id: appEnabled id heavyCfg.includeCreativeSuite) creativeUserApps;
  enabledCreativeSystemApps = builtins.filter (id: appEnabled id heavyCfg.includeCreativeSuite) creativeSystemApps;
  enabledDevGameUserApps = builtins.filter (id: appEnabled id heavyCfg.includeDevAndGameApps) devGameUserApps;

  profileUserApps =
    baseUserApps
    ++ lib.optionals sp.features.dropbox [ "com.dropbox.Client" ]
    ++ lib.optionals sp.features.androidContinuity [ "org.localsend.localsend_app" ]
    ++ enabledCreativeUserApps
    ++ enabledDevGameUserApps;

  profileSystemApps =
    [ "org.adishatz.Screenshot" ]
    ++ enabledCreativeSystemApps;

  normalizePkg = entry:
    if builtins.isString entry then
      { appId = entry; origin = "flathub"; }
    else
      {
        appId = entry.appId;
        origin =
          if entry ? origin && builtins.isString entry.origin && entry.origin != "" then
            entry.origin
          else
            "flathub";
      };

  toNixFlatpakPkg = entry:
    if entry.origin == "flathub" then
      entry.appId
    else
      { inherit (entry) appId origin; };

  pkgAppId = entry:
    if builtins.isString entry then entry else entry.appId;

  dedupBy = keyFn: list:
    (builtins.foldl' (acc: item:
      let
        k = keyFn item;
      in
      if builtins.elem k acc.seen then
        acc
      else
        {
          seen = acc.seen ++ [ k ];
          out = acc.out ++ [ item ];
        }
    ) { seen = [ ]; out = [ ]; } list).out;

  rawManifest =
    if cfg.manifestFile != null && builtins.pathExists cfg.manifestFile then
      builtins.fromJSON (builtins.readFile cfg.manifestFile)
    else
      { };

  getList = attr:
    if builtins.hasAttr attr rawManifest && builtins.isList rawManifest.${attr} then
      rawManifest.${attr}
    else
      [ ];

  manifestUserEntries = dedupBy (e: e.appId) (map normalizePkg (getList "userApps"));
  manifestSystemEntries = dedupBy (e: e.appId) (map normalizePkg (getList "systemApps"));
  excludedUserApps = lib.unique (getList "excludedUserApps");
  excludedSystemApps = lib.unique (getList "excludedSystemApps");

  manifestUserIds = map (e: e.appId) manifestUserEntries;
  manifestSystemIds = map (e: e.appId) manifestSystemEntries;

  effectiveProfileUserApps = builtins.filter (id:
    !(builtins.elem id excludedUserApps)
    && !(builtins.elem id manifestUserIds)
    && !(builtins.elem id manifestSystemIds)
  ) profileUserApps;

  effectiveProfileSystemApps = builtins.filter (id:
    !(builtins.elem id excludedSystemApps)
    && !(builtins.elem id manifestSystemIds)
    && !(builtins.elem id manifestUserIds)
  ) profileSystemApps;

  userApps = effectiveProfileUserApps ++ map toNixFlatpakPkg manifestUserEntries;
  systemApps = effectiveProfileSystemApps ++ map toNixFlatpakPkg manifestSystemEntries;

  userAppIds = map pkgAppId userApps;
  systemAppIds = map pkgAppId systemApps;

  defaultRemotes = [ {
    name = "flathub";
    location = "https://dl.flathub.org/repo/flathub.flatpakrepo";
  } ];

  normalizeRemote = r: {
    name = r.name or "";
    location = r.location or "";
  };

  manifestUserRemotes = map normalizeRemote (getList "userRemotes");
  manifestSystemRemotes = map normalizeRemote (getList "systemRemotes");

  userRemotes = dedupBy (r: r.name) (defaultRemotes ++ manifestUserRemotes);
  systemRemotes = dedupBy (r: r.name) (defaultRemotes ++ manifestSystemRemotes);

  common = {
    uninstallUnmanaged = true;
    update = {
      onActivation = false;
      auto = { enable = true; onCalendar = "daily"; };
    };
  };

  asusRenderFlag = "--render-node-override=${displayNode}";

  chromiumFlagFiles = lib.filterAttrs (app: _:
    builtins.elem app userAppIds
  ) {
    "com.discordapp.Discord" = "discord-flags.conf";
    "com.spotify.Client" = "spotify-flags.conf";
    "md.obsidian.Obsidian" = "obsidian/user-flags.conf";
  };

  chromiumExecApps = builtins.filter (app:
    appEnabled app heavyCfg.includeDevAndGameApps && builtins.elem app userAppIds
  ) [
    "com.tradingview.tradingview"
  ];
  hasChromiumRenderPins = (chromiumFlagFiles != { }) || (chromiumExecApps != [ ]);

  renderNodeSetup = pkgs.writeShellScript "flatpak-chromium-render-node" ''
    set -eu
    PATH=${lib.makeBinPath [ pkgs.coreutils pkgs.gnugrep pkgs.gnused ]}
    flag='${asusRenderFlag}'

    ensure_flag() {
      file="$HOME/.var/app/$1/config/$2"
      f="$3"
      if grep -qxF -- "$f" "$file" 2>/dev/null; then return 0; fi
      mkdir -p "$(dirname "$file")"
      if [ -s "$file" ] && [ -n "$(tail -c1 "$file")" ]; then echo >> "$file"; fi
      printf '%s\n' "$f" >> "$file"
    }

    ensure_app_flags() {
      ensure_flag "$1" "$2" "$flag"
      ensure_flag "$1" "$2" "--enable-gpu-rasterization"
      ensure_flag "$1" "$2" "--enable-smooth-scrolling"
      ensure_flag "$1" "$2" "--ignore-gpu-blocklist"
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

    ${lib.concatStrings (lib.mapAttrsToList (app: rel: "ensure_app_flags '${app}' '${rel}'\n") chromiumFlagFiles)}
    ${lib.concatMapStrings (app: "override_exec '${app}'\n") chromiumExecApps}
  '';

  ringoFlatpakApply = pkgs.writeShellApplication {
    name = "ringo-flatpak-apply";
    runtimeInputs = [ pkgs.coreutils pkgs.jq pkgs.git ];
    text = ''
      if [ "$#" -lt 1 ] || [ -z "$1" ]; then
        echo "usage: ringo-flatpak-apply <src_json> [nixos_dir]" >&2
        exit 2
      fi
      src="$1"
      nixos_dir="''${2:-/etc/nixos}"
      dst="$nixos_dir/flatpak-apps.json"

      if [ ! -f "$src" ]; then
        echo "ringo-flatpak-apply: input file not found: $src" >&2
        exit 1
      fi
      if [ ! -d "$nixos_dir" ]; then
        echo "ringo-flatpak-apply: target directory not found: $nixos_dir" >&2
        exit 1
      fi

      if ! jq -e '
        def valid_app_id:
          type == "string" and test("^[A-Za-z0-9_-]+(\\.[A-Za-z0-9_-]+){2,}$");
        def valid_remote_name:
          type == "string" and test("^[A-Za-z0-9._-]+$");
        def valid_remote_url:
          type == "string" and test("^https?://.+");
        def valid_app_entry:
          valid_app_id
          or (
            type == "object"
            and (.appId | valid_app_id)
            and ((has("origin") | not) or (.origin | valid_remote_name))
          );
        def valid_remote_entry:
          type == "object"
          and (.name | valid_remote_name)
          and (.location | valid_remote_url);
        type == "object"
        and ((has("schemaVersion") | not) or (.schemaVersion | type == "number"))
        and ((has("userApps") | not) or ((.userApps | type == "array") and (.userApps | all(valid_app_entry))))
        and ((has("systemApps") | not) or ((.systemApps | type == "array") and (.systemApps | all(valid_app_entry))))
        and ((has("excludedUserApps") | not) or ((.excludedUserApps | type == "array") and (.excludedUserApps | all(valid_app_id))))
        and ((has("excludedSystemApps") | not) or ((.excludedSystemApps | type == "array") and (.excludedSystemApps | all(valid_app_id))))
        and ((has("userRemotes") | not) or ((.userRemotes | type == "array") and (.userRemotes | all(valid_remote_entry))))
        and ((has("systemRemotes") | not) or ((.systemRemotes | type == "array") and (.systemRemotes | all(valid_remote_entry))))
      ' "$src" >/dev/null; then
        echo "ringo-flatpak-apply: invalid JSON structure or field value in $src" >&2
        exit 2
      fi

      owner=""
      if [ "$(id -u)" -eq 0 ]; then
        if [ -e "$dst" ]; then
          owner="$(stat -c '%u:%g' "$dst" 2>/dev/null || true)"
        elif [ -d "$nixos_dir" ]; then
          owner="$(stat -c '%u:%g' "$nixos_dir" 2>/dev/null || true)"
        fi
      fi

      tmp="$(mktemp "$nixos_dir/.flatpak-apps.json.XXXXXX")"
      trap 'rm -f "$tmp"' EXIT
      jq -S '
        def norm_app:
          if type == "string" then
            { appId: ., origin: "flathub" }
          else
            { appId: .appId, origin: ((.origin // "flathub") | if . == "" then "flathub" else . end) }
          end;
        def norm_apps(a):
          (a // []) | map(norm_app) | sort_by(.appId) | unique_by(.appId);
        def norm_ids(a):
          (a // []) | sort | unique;
        def norm_remotes(a):
          (a // []) | map({ name: .name, location: .location }) | sort_by(.name) | unique_by(.name);
        {
          schemaVersion: (.schemaVersion // 1),
          userApps: norm_apps(.userApps),
          systemApps: norm_apps(.systemApps),
          excludedUserApps: norm_ids(.excludedUserApps),
          excludedSystemApps: norm_ids(.excludedSystemApps),
          userRemotes: norm_remotes(.userRemotes),
          systemRemotes: norm_remotes(.systemRemotes)
        }
      ' "$src" > "$tmp"
      chmod 0644 "$tmp"
      if [ -n "$owner" ]; then
        chown "$owner" "$tmp"
      fi
      mv -f "$tmp" "$dst"
      trap - EXIT

      if [ -d "$nixos_dir/.git" ]; then
        if ! git -c "safe.directory=$nixos_dir" -C "$nixos_dir" ls-files --error-unmatch flatpak-apps.json >/dev/null 2>&1; then
          git -c "safe.directory=$nixos_dir" -C "$nixos_dir" add -N flatpak-apps.json >/dev/null 2>&1 || true
          if [ -n "$owner" ] && [ -e "$nixos_dir/.git/index" ]; then
            chown "$owner" "$nixos_dir/.git/index" 2>/dev/null || true
          fi
        fi
      fi

      echo "Saved declarative Flatpak manifest to $dst"
    '';
  };
in
{
  options.ringo.flatpak = {
    manifestFile = lib.mkOption {
      type = lib.types.nullOr lib.types.path;
      default = null;
      description = "Optional JSON manifest file (flatpak-apps.json) written by Ringo Software to declaratively manage Flatpak apps and remotes.";
    };
  };

  config = {
    assertions = [
      {
        assertion = builtins.length (lib.unique (userAppIds ++ systemAppIds))
          == builtins.length (userAppIds ++ systemAppIds);
        message = "Flatpak アプリは user / system のどちらか一方へ一度だけ宣言してください。";
      }
      {
        assertion = builtins.all (r: r.name != "" && r.location != "") (userRemotes ++ systemRemotes);
        message = "Flatpak リモート宣言には空でない name と location が必要です。";
      }
    ];

    services.flatpak = common // {
      enable = true;
      remotes = systemRemotes;
      packages = systemApps;
      uninstallUnused = false;
    };

    environment.etc."ringo/flatpak-declared.json".text = builtins.toJSON {
      schemaVersion = 1;
      profileUserApps = profileUserApps;
      profileSystemApps = profileSystemApps;
      effectiveUserApps = userAppIds;
      effectiveSystemApps = systemAppIds;
      manifestUserApps = manifestUserEntries;
      manifestSystemApps = manifestSystemEntries;
      excludedUserApps = excludedUserApps;
      excludedSystemApps = excludedSystemApps;
      userRemotes = userRemotes;
      systemRemotes = systemRemotes;
      builtinRemotes = [ "flathub" ];
    };

    environment.systemPackages = [ ringoFlatpakApply ];

    # 起動・ログイン直後の同期負荷を避け、遅延タイマーと宣言ファイル変更検知で実行する。
    # (ringo-software からの明示 start や日次 update タイマー、activation は維持)
    systemd.services.flatpak-managed-install.wantedBy = lib.mkForce [ ];
    systemd.timers.flatpak-managed-install-boot = {
      description = "Deferred system Flatpak declarative sync after boot";
      wantedBy = [ "timers.target" ];
      timerConfig = {
        OnBootSec = "30s";
        AccuracySec = "5s";
        Unit = "flatpak-managed-install.service";
      };
    };
    systemd.paths.flatpak-managed-install-declared = {
      description = "Watch declarative system Flatpak manifest changes";
      wantedBy = [ "multi-user.target" ];
      pathConfig = {
        PathChanged = "/etc/ringo/flatpak-declared.json";
        Unit = "flatpak-managed-install.service";
      };
    };

    # 大容量 Flatpak アプリの宣言的インストール中に既定の 5 分タイムアウトで中断しないよう延長する。
    systemd.services."home-manager-${ringoInstall.userName}".serviceConfig.TimeoutStartSec =
      lib.mkForce "30m";

    home-manager.users.${ringoInstall.userName} = {
      services.flatpak = common // {
        remotes = userRemotes;
        packages = userApps;
        overrides.settings = lib.mkMerge [
          (lib.mkIf (appEnabled "com.google.AndroidStudio" heavyCfg.includeDevAndGameApps && builtins.elem "com.google.AndroidStudio" userAppIds && (config.fileSystems ? "/mnt/backup")) {
            "com.google.AndroidStudio".Context.filesystems = [ "/mnt/backup/android-development" ];
          })
          (lib.mkIf (pinGpu && appEnabled "com.vscodium.codium" heavyCfg.includeDevAndGameApps && builtins.elem "com.vscodium.codium" userAppIds) {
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

      systemd.user.services.flatpak-managed-install.Install.WantedBy = lib.mkForce [ ];
      systemd.user.timers.flatpak-managed-install-login = {
        Unit.Description = "Deferred user Flatpak declarative sync after login";
        Timer = {
          OnStartupSec = "30s";
          AccuracySec = "5s";
          Unit = "flatpak-managed-install.service";
        };
        Install.WantedBy = [ "timers.target" ];
      };
    };
  };
}
