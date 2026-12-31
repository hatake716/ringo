# modules/packages.nix — システム全体にインストールする共通パッケージと CLI 環境。
# 既定 (8 GB Intel ノート): 軽量な共通ツール・Ringo 基本アプリのみ。
# SP モードの各機能に応じて重いツール・GPU/VM/AI/周辺機器アプリを段階的に追加する。

{ config, pkgs, lib, ... }:

let
  sp = config.ringo.spMode;
  gpuOn = sp.features.amdDualGpu;
  gpuCfg = sp.settings.amdDualGpu;
  gpuVendor = if gpuOn then gpuCfg.gpuVendor else "auto";
  pinDisplayNode = gpuOn && gpuCfg.dualGpuEnable && gpuCfg.displayGpuPci != "";
  displayNode = "/dev/dri/by-path/pci-${gpuCfg.displayGpuPci}-render";
  chromiumSmoothGpuFlags = "--enable-gpu-rasterization --enable-smooth-scrolling --ignore-gpu-blocklist";
  heavy = sp.features.heavyFlatpakApps;
  heavyCfg = sp.settings.heavyFlatpakApps;
  heavyAppEnabled = key:
    heavy && (if builtins.hasAttr key heavyCfg.apps then heavyCfg.apps.${key} else heavyCfg.includeDesktopAiApps);
  periph = sp.features.peripheralsAndCooling;
  periphCfg = sp.settings.peripheralsAndCooling;

  wrapRingoElectronApp =
    {
      pkg,
      name ? "${pkg.pname}-${pkg.version}",
      binName,
      extraAliases ? [ ],
      extraPath ? [ ],
      postWrap ? "",
    }:
    pkgs.symlinkJoin {
      inherit name;
      paths = [ pkg ];
      nativeBuildInputs = [ pkgs.makeShellWrapper ];
      postBuild = ''
        rm "$out/bin/${binName}"
        ${lib.concatMapStringsSep "\n" (alias: ''rm -f "$out/bin/${alias}"'') extraAliases}
        makeShellWrapper ${pkg}/bin/${binName} "$out/bin/${binName}" \
          ${lib.concatStringsSep " \\\n        " (
            lib.optional pinDisplayNode ''--run 'node=${displayNode}; if [ -c "$node" ]; then set -- "--render-node-override=$node" "$@"; fi' ''
            ++ lib.optional (extraPath != [ ]) "--suffix PATH : ${lib.makeBinPath extraPath}"
            ++ [
              ''--add-flags "${chromiumSmoothGpuFlags}"''
              ''--add-flags "\''${NIXOS_OZONE_WL:+\''${WAYLAND_DISPLAY:+--enable-wayland-ime=true}}"''
            ]
          )}
        ${lib.concatMapStringsSep "\n" (alias: ''ln -s ${binName} "$out/bin/${alias}"'') extraAliases}
        ${postWrap}
      '';
      meta = pkg.meta;
    };

  chromiumBrowser = wrapRingoElectronApp {
    pkg = pkgs.chromium;
    binName = "chromium";
    extraAliases = [ "chromium-browser" ];
  };

  antigravityHub = wrapRingoElectronApp {
    pkg = pkgs.antigravity-hub;
    binName = "antigravity";
    extraAliases = [ "antigravity-desktop" ];
    extraPath = [ pkgs.xdg-utils pkgs.git pkgs.bubblewrap ];
  };

  chatgptDesktop = wrapRingoElectronApp {
    pkg = pkgs.chatgpt;
    binName = "chatgpt";
    extraAliases = [ "codex-desktop" ];
    postWrap = ''
      # ChatGPT デスクトップの MimeType から一般 http/https を除外し、
      # システム設定「アプリケーション → Web ブラウザ」候補への誤混入を防ぐ。
      if [ -f "$out/share/applications/chatgpt.desktop" ]; then
        rm "$out/share/applications/chatgpt.desktop"
        sed -E 's|x-scheme-handler/https?;||g' \
          ${pkgs.chatgpt}/share/applications/chatgpt.desktop \
          > "$out/share/applications/chatgpt.desktop"
      fi
    '';
  };

  claudeDesktop = wrapRingoElectronApp {
    pkg = pkgs.localPackages.claude-desktop;
    binName = "claude-desktop";
  };

  vscodiumRingo =
    let
      pkg = pkgs.localPackages.vscodium-ringo;
    in
    pkgs.symlinkJoin {
      name = "${pkg.pname}-${pkg.version}";
      paths = [ pkg ];
      nativeBuildInputs = [ pkgs.makeShellWrapper ];
      postBuild = ''
        rm "$out/bin/codium"
        makeShellWrapper ${pkg}/bin/codium "$out/bin/codium" \
          --run 'case " $* " in *" --version "*|*" --help "*|*" --list-extensions "*|*" --locate-shell-integration-path "*) ;; *) cfg="''${XDG_CONFIG_HOME:-$HOME/.config}/VSCodium/User/settings.json"; if [ ! -e "$cfg" ] && [ -w "$HOME" ]; then if [ -n "''${DBUS_SESSION_BUS_ADDRESS:-}" ] && command -v ringo-appearance-apply >/dev/null 2>&1; then ringo-appearance-apply >/dev/null 2>&1 || true; fi; if [ ! -e "$cfg" ]; then mkdir -p "$(dirname "$cfg")" 2>/dev/null || true; printf "{\n  \"workbench.colorTheme\": \"Ringo Dark\",\n  \"workbench.productIconTheme\": \"jetbrains-product-icon-theme\"\n}\n" > "$cfg" 2>/dev/null || true; fi; fi ;; esac'${lib.optionalString pinDisplayNode '' \
          --run 'case " $* " in *" --version "*|*" --help "*|*" --list-extensions "*|*" --locate-shell-integration-path "*) ;; *) node=${displayNode}; if [ -c "$node" ]; then set -- "--render-node-override=$node" "$@"; fi ;; esac' ''}
      '';
      passthru = (pkg.passthru or { }) // {
        inherit (pkg) pname version;
      };
      meta = pkg.meta;
    };

  # PATH に mesa-overlay-control.py / mesa-screenshot-control.py だけを出す
  # (Vulkan ICD/レイヤー重複回避のため bin のみ露出)。
  mesaOverlayTools = pkgs.runCommand "mesa-overlay-tools-${pkgs.mesa.version}" { } ''
    mkdir -p "$out/bin"
    for f in ${pkgs.mesa}/bin/*; do
      ln -s "$f" "$out/bin/$(basename "$f")"
    done
  '';
in
{
  nixpkgs.config.allowUnfree = true;

  environment.systemPackages = with pkgs; (
    # ---- 全端末共通 (8 GB 既定プロファイル・初期インストールアプリ含む) -----
    [
      localPackages.cleanup-temp-rs
      localPackages.package-update-rs
      localPackages.agent-memory-rs
      localPackages.x-viewer-rs
      # 初期インストール Web ブラウザ・エディター & AI エージェント (CLI + デスクトップアプリ)
      chromiumBrowser
      vscodiumRingo
      codex
      claude-code
      antigravity-cli
      chatgptDesktop
      claudeDesktop
      antigravityHub
      clipcat
      fastfetch
      flatpak-xdg-utils
      gh
      git
      htop
      libinput-gestures
      lm_sensors
      lshw
      neovim
      pciutils
      w3m
      wget
    ]
    # ---- SP GPU 最適化: ベンダー別ツール群 (AMD / Intel / NVIDIA / auto) ----
    ++ lib.optionals (gpuOn && gpuVendor == "amd") [
      amd-blis
      amd-ucodegen
      amdctl
      amdenc
      amdfwtool
      amdgpu_top
      radeon-profile
      radeontools
      rocmPackages.clr
      rocmPackages.rocminfo
      rocmPackages.rpp
      mesaOverlayTools
    ]
    ++ lib.optionals (gpuOn && gpuVendor == "intel") [
      intel-gpu-tools
      nvtop
      mesaOverlayTools
    ]
    ++ lib.optionals (gpuOn && gpuVendor == "nvidia") (
      [ mesaOverlayTools ]
      ++ lib.optionals gpuCfg.nvidiaCudaToolsEnable [ nvtop ]
    )
    ++ lib.optionals (gpuOn && gpuVendor == "auto") [
      intel-gpu-tools
      mesaOverlayTools
    ]
    # ---- SP steamGaming: ゲーム支援ツール -----------------------------------
    ++ lib.optionals sp.features.steamGaming [
      goverlay
      gpu-screen-recorder-gtk
      lsfg-vk
      lsfg-vk-ui
      mangohud
      steam-run
    ]
    # ---- SP virtualisation: 仮想化補助ツール --------------------------------
    ++ lib.optionals sp.features.virtualisation [
      libguestfs
      vde2
      virt-viewer
      looking-glass-client
    ]
    # ---- SP googleDrive: rclone ---------------------------------------------
    ++ lib.optionals sp.features.googleDrive [
      rclone
    ]
    # ---- SP peripheralsAndCooling: 汎用・個別周辺機器アプリ -----------------
    ++ lib.optionals (periph && periphCfg.elecomMouseEnable) [
      localPackages.elecom-mouse-rs
    ]
    ++ lib.optionals (periph && periphCfg.steelLegendRgbEnable) [
      localPackages.steel-legend-rgb-rs
    ]
    ++ lib.optionals (periph && periphCfg.ratbagdEnable) [
      piper
    ]
    ++ lib.optionals (periph && periphCfg.solaarEnable) [
      solaar
    ]
    ++ lib.optionals (periph && periphCfg.qmkKeyboardEnable) [
      vial
    ]
    # ---- SP androidContinuity / androidDev: adb / scrcpy --------------------
    ++ lib.optionals (sp.features.androidContinuity || sp.features.androidDev) [
      android-tools
    ]
    ++ lib.optionals sp.features.androidContinuity [
      localPackages.qtscrcpy
    ]
    # ---- SP strataAi: 追加 AI 監視・ビルドツールチェイン --------------------
    ++ lib.optionals sp.features.strataAi [
      claude-monitor
      cargo
      clang
      gcc
      boost
      bash-language-server
      perl
    ]
    # ---- SP heavyFlatpakApps: 追加開発・メディア個別パッケージ --------------
    ++ lib.optionals (heavyAppEnabled "ffmpeg-full") [ ffmpeg-full ]
    ++ lib.optionals (heavyAppEnabled "flatpak-builder") [ flatpak-builder ]
    ++ lib.optionals (heavyAppEnabled "gparted") [ gparted ]
    ++ lib.optionals (heavyAppEnabled "librepods") [ librepods ]
    ++ lib.optionals (heavyAppEnabled "rustc") [ rustc ]
  );

  ## ---- 既定の端末 (ringo-terminal) -----------------------------------------
  environment.variables.TERMINAL = "ringo-terminal";
  xdg.terminal-exec.enable = true;
  xdg.terminal-exec.settings = {
    GNOME = [ "org.ringo.Terminal.desktop" ];
    default = [ "org.ringo.Terminal.desktop" ];
  };

  ## ---- CLI ツールの設定 ----------------------------------------------------
  programs.tmux = {
    enable = true;
    baseIndex = 1;
    clock24 = true;
    historyLimit = 10000;
    keyMode = "vi";
    plugins = with pkgs.tmuxPlugins; [ sensible resurrect continuum ];
    terminal = "tmux-256color";
  };

  programs.gnupg.agent.enable = true;
  programs.gnupg.agent.enableSSHSupport = true;

  ## ---- 外部バイナリの実行支援 ----------------------------------------------
  programs.nix-ld.enable = true;
  programs.nix-ld.libraries = [ ];

  programs.appimage.enable = true;
  programs.appimage.binfmt = true;

  programs.fuse.userAllowOther = true;

  ## ---- スマートフォン連携 (SP androidContinuity) ---------------------------
  programs.kdeconnect.enable =
    sp.features.androidContinuity && sp.settings.androidContinuity.kdeconnectEnable;
  programs.kdeconnect.package = pkgs.localPackages.kdeconnect-rs;
}
