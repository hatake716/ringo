# installer/iso.nix — Ringo OS インストールメディア (UEFI / Legacy BIOS ハイブリッド ISO)。
#
# 特徴:
# - 起動すると tty1 上で Wayland キオスク (cage + foot, WLR_RENDERER=pixman) により
#   Noto Sans CJK JP + 24bit TrueColor のターミナルで対話型インストーラー `ringo-installer` を自動起動。
#   DRM/KMS が使えない環境では Linux VT へ自動フォールバック。
# - キーボード配列選択 (jp / us) に合わせてライブ環境の XKB / コンソール配列を即時切替。
# - 16 GB USB メディア (実効 ~14.3–14.9 GiB) に余裕で収まる完全オフライン対応構成:
#   - Ringo 標準ベースクロージャ全体（Chromium・Codex・Claude Code・Antigravity CLI & デスクトップ含む）+
#     ロック済み Flake 入力を内蔵 -> 単独導入・デュアルブートとも 100% オフラインで完結
#   - 導入後の SP 拡張は、システム設定「Ringo SPモード」の AI プロンプトから実機に合わせて構成

{
  config,
  lib,
  pkgs,
  modulesPath,
  nixpkgs,
  nixpkgs-kernel,
  crane,
  home-manager,
  nix-flatpak,
  ringo8gbSystem,
  ringo8gbInstalledUefiJp,
  ringo8gbInstalledUefiDualBoot,
  ringo8gbInstalledBiosUs,
  spPkgs,
  ...
}:

let
  installerPkg = pkgs.localPackages.ringo-installer-rs;
  bootArtwork = import ./boot-artwork.nix { inherit pkgs; };

  # インストール先 /etc/nixos へ複製するクリーンな Ringo Flake ソース。
  # ホワイトリスト方式で Ringo OS 汎用ファイルのみ抽出し、開発機固有データや
  # .git / target / result を混入させない。開発リポジトリからのビルド時は
  # 汎用 Flake オーバーレイ (flake.nix / README.md / LICENSE 等) を自動適用する。
  hasPublicOverlay = builtins.pathExists ../public-sync/overlay/flake.nix;

  allowlistedFullDirs = [
    "desktop"
    "apps"
    "pkgs"
    "modules"
    "installer"
    "LICENSES"
  ];

  allowlistedTopFiles = [
    "flake.nix"
    "flake.lock"
    "configuration.nix"
    "hardware-configuration.nix"
    "update.sh"
    "README.md"
    "LICENSE"
    ".gitignore"
    ".gitattributes"
  ];

  allowlistedExactPaths = [
    "profiles"
    "profiles/ringo-sp.nix"
    "lib"
    "lib/install-config.nix"
    "home"
    "home/ringo-user.nix"
    "docs"
    "docs/AGENT-MEMORY.md"
    "docs/assets"
    "docs/opencode-migration"
    "docs/opencode-migration/files"
    "docs/opencode-migration/files/opencode.template.json"
    "restore"
    "restore/fan-studio"
    "restore/fan-studio/profiles.json"
    "vms"
    "vms/googlebook-os"
    "vms/googlebook-os/graphics"
    "vms/googlebook-os/graphics/virglrenderer"
    "vms/windows11"
    "vms/windows11/deny-device-open.bpf.c"
    "vms/windows11/device-open-guard.c"
    "vms/windows11/sd-handoff-extension.py"
    "vms/windows11/icon.svg"
    "tests"
    "tests/check_looking_glass_handlers.py"
    "tests/test_package_update.py"
    "tests/test_steam_lossless_dll.py"
    "tests/steam_gpu_topology.py"
    "tests/test_ringo_installer.py"
  ];

  rawSanitizedFlakeSrc = lib.cleanSourceWith {
    src = ../.;
    filter = path: type:
      let
        rootPrefix = toString ../. + "/";
        rel = lib.removePrefix rootPrefix (toString path);
        base = builtins.baseNameOf path;
        topDir = builtins.head (lib.splitString "/" rel);
        notIgnored =
          !(builtins.elem base [
            ".git"
            "target"
            "__pycache__"
          ])
          && !(lib.hasPrefix "result" base)
          && !(lib.hasSuffix ".pyc" base)
          && !(lib.hasSuffix ".pyo" base)
          && !(lib.hasSuffix ".backup" base)
          && lib.cleanSourceFilter path type;
        isAllowed =
          builtins.elem topDir allowlistedFullDirs
          || builtins.elem rel allowlistedTopFiles
          || builtins.elem rel allowlistedExactPaths
          || lib.hasPrefix "docs/assets/" rel
          || lib.hasPrefix "vms/googlebook-os/graphics/virglrenderer/" rel;
      in
      notIgnored && isAllowed;
  };

  sanitizedOverlaySrc = lib.cleanSourceWith {
    src = ../public-sync/overlay;
    filter = path: type:
      let
        rootPrefix = toString ../public-sync/overlay + "/";
        rel = lib.removePrefix rootPrefix (toString path);
        base = builtins.baseNameOf path;
        topDir = builtins.head (lib.splitString "/" rel);
      in
      topDir != ".github"
      && !(builtins.elem base [ ".git" "__pycache__" ])
      && !(lib.hasSuffix ".pyc" base)
      && !(lib.hasSuffix ".pyo" base)
      && lib.cleanSourceFilter path type;
  };

  sanitizedFlakeSrc =
    pkgs.runCommandLocal "ringo-installer-flake-src" {
      nativeBuildInputs = [ pkgs.python3 ];
    } (''
      mkdir -p "$out"
      cp -a ${rawSanitizedFlakeSrc}/. "$out/"
      chmod -R u+w "$out"
    '' + lib.optionalString hasPublicOverlay ''
      cp -a --no-preserve=ownership ${sanitizedOverlaySrc}/. "$out/"
      chmod -R u+w "$out"
      python3 - "$out" <<'PYEOF'
      import re
      import sys
      import textwrap
      from pathlib import Path

      out = Path(sys.argv[1])

      def sub_required(rel: str, pattern: str, repl: str, *, expected: int | None = None, min_count: int = 1, flags: int = 0) -> None:
          p = out / rel
          text = p.read_text(encoding="utf-8")
          new_text, count = re.subn(pattern, repl, text, flags=flags)
          if expected is not None:
              assert count == expected, f"{rel}: expected {expected} match(es) for {pattern!r}, got {count}"
          else:
              assert count >= min_count, f"{rel}: expected >= {min_count} match(es) for {pattern!r}, got {count}"
          p.write_text(new_text, encoding="utf-8")

      def replace_exact(rel: str, old: str, new: str) -> None:
          p = out / rel
          text = p.read_text(encoding="utf-8")
          assert old in text, f"{rel}: anchor not found: {old!r}"
          p.write_text(text.replace(old, new, 1), encoding="utf-8")

      # 1. Strip dev-machine MAC/UUID defaults & unconditional mounts/RAID in modules/ringo-profile.nix
      sub_required(
          "modules/ringo-profile.nix",
          r'blockedMac = strOpt "[^"]*"',
          'blockedMac = strOpt ""',
          expected=1,
      )
      sub_required(
          "modules/ringo-profile.nix",
          r'(steamUuid|backupUuid|raidUuid) = strOpt "[^"]*"',
          r'\1 = strOpt ""',
          expected=3,
      )
      replace_exact(
          "modules/ringo-profile.nix",
          textwrap.indent(textwrap.dedent("""
            mounts = mkOption {
              type = types.listOf storageMountSubmodule;
              default = [
                {
                  mountPoint = "/mnt/steam";
                  device = "UUID=''${cfg.settings.extraStorage.steamUuid}";
                  fsType = "ext4";
                  options = "rw,nofail,noatime";
                  hideInFileManager = false;
                  shareInVm = true;
                }
                {
                  mountPoint = "/mnt/backup";
                  device = "UUID=''${cfg.settings.extraStorage.backupUuid}";
                  fsType = "ext4";
                  options = "rw,nofail,noatime";
                  hideInFileManager = true;
                  shareInVm = true;
                }
              ];
              description = "List of additional storage mounts managed declaratively.";
            };
            raidArrays = mkOption {
              type = types.listOf raidArraySubmodule;
              default = [
                {
                  deviceName = "/dev/md/backup";
                  level = "raid1";
                  uuid = cfg.settings.extraStorage.raidUuid;
                  metadata = "1.2";
                  arrayName = "nixos:backup";
                }
              ];
              description = "List of software MD RAID arrays (RAID 0/1/5/6/10).";
            };
          """).strip("\n"), "        "),
          textwrap.indent(textwrap.dedent("""
            mounts = mkOption {
              type = types.listOf storageMountSubmodule;
              default =
                lib.optionals (cfg.settings.extraStorage.steamUuid != "") [
                  {
                    mountPoint = "/mnt/steam";
                    device = "UUID=''${cfg.settings.extraStorage.steamUuid}";
                    fsType = "ext4";
                    options = "rw,nofail,noatime";
                    hideInFileManager = false;
                    shareInVm = true;
                  }
                ]
                ++ lib.optionals (cfg.settings.extraStorage.backupUuid != "") [
                  {
                    mountPoint = "/mnt/backup";
                    device = "UUID=''${cfg.settings.extraStorage.backupUuid}";
                    fsType = "ext4";
                    options = "rw,nofail,noatime";
                    hideInFileManager = true;
                    shareInVm = true;
                  }
                ];
              description = "List of additional storage mounts managed declaratively.";
            };
            raidArrays = mkOption {
              type = types.listOf raidArraySubmodule;
              default = lib.optionals (cfg.settings.extraStorage.raidUuid != "") [
                {
                  deviceName = "/dev/md/backup";
                  level = "raid1";
                  uuid = cfg.settings.extraStorage.raidUuid;
                  metadata = "1.2";
                  arrayName = "ringo:backup";
                }
              ];
              description = "List of software MD RAID arrays (RAID 0/1/5/6/10).";
            };
          """).strip("\n"), "        "),
      )

      # 2. Replace default username fallbacks in lib/install-config.nix
      sub_required(
          "lib/install-config.nix",
          r'userName = getStr "userName" "[^"]*";',
          'userName = getStr "userName" "ringo";',
          expected=1,
      )
      sub_required(
          "lib/install-config.nix",
          r'#   既存の \S+ / Asia/Tokyo',
          '#   既定の ringo / Asia/Tokyo',
          expected=1,
      )

      # 3. Replace default userName fallbacks in desktop modules
      for mod_rel in [
          "desktop/ringo/modules/tailscale-tray.nix",
          "desktop/ringo/modules/win11-usb-tray.nix",
          "desktop/ringo/core/modules/tuigreet.nix",
          "desktop/ringo/core/modules/ringo-session.nix",
      ]:
          sub_required(
              mod_rel,
              r'userName = "[^"]*"',
              'userName = "ringo"',
              min_count=1,
          )

      # 4. Sanitize home/ringo-user.nix comment
      sub_required(
          "home/ringo-user.nix",
          r'# home/\S+\.nix と同じ fish',
          '# 汎用ユーザー向けに fish',
          expected=1,
      )

      # 5. Sanitize tests/test_ringo_installer.py default username expectation
      sub_required(
          "tests/test_ringo_installer.py",
          r'self\.assertEqual\(cfg\["userName"\], "[^"]*"\)',
          'self.assertEqual(cfg["userName"], "ringo")',
          expected=1,
      )
      sub_required(
          "tests/test_ringo_installer.py",
          r'# 1\. Missing ringo-install\.json preserves existing \S+ / Asia/Tokyo',
          '# 1. Missing ringo-install.json uses default ringo / Asia/Tokyo',
          expected=1,
      )
      PYEOF
    '');

  # Ringo ダーク配色 (tuigreet の #0d1a2a + 5 色プリズム) と日本語フォントを備えた foot 設定。
  footConfig = pkgs.writeText "ringo-installer-foot.ini" ''
    [main]
    term=xterm-256color
    font=Fira Mono:size=12,Noto Sans Mono CJK JP:size=12,Noto Sans CJK JP:size=12
    dpi-aware=no
    pad=16x12 center
    box-drawings-uses-font-glyphs=no
    bold-text-in-bright=no

    [scrollback]
    lines=2000

    [cursor]
    style=beam
    blink=yes

    [colors-dark]
    alpha=1.0
    background=0d1a2a
    foreground=f3f4f8
    regular0=0d1a2a
    regular1=5b76ff
    regular2=29ffe3
    regular3=19d1ff
    regular4=0a84ff
    regular5=8966ff
    regular6=60afff
    regular7=999ea9
    bright0=4b63ab
    bright1=8fa2ff
    bright2=6dffec
    bright3=63e0ff
    bright4=168aff
    bright5=af97ff
    bright6=58abff
    bright7=f3f4f8
  '';

  # cage + foot で日本語・TrueColor 対応ターミナルインストーラーを起動し、
  # ステップ 2 でキーボード配列 (jp / us) が変更された場合は state.env を引き継いで即座に再起動する。
  # DRM/KMS が使えない環境 (シリアルコンソール等) では直接 tty1 上で実行する。
  installerSession = pkgs.writeShellApplication {
    name = "ringo-installer-session";
    runtimeInputs = [
      pkgs.cage
      pkgs.foot
      pkgs.coreutils
      pkgs.kbd
      pkgs.plymouth
      pkgs.bashInteractive
      installerPkg
    ];
    text = ''
      export LANG=ja_JP.UTF-8
      export LC_ALL=ja_JP.UTF-8
      export PATH="/run/current-system/sw/bin:$PATH"

      # Plymouth ブートスプラッシュが起動中なら DRM マスターを解放してインストーラーへ引き継ぐ。
      plymouth quit --wait 2>/dev/null || true

      state_dir="/run/ringo-installer"
      state_file="$state_dir/state.env"
      runtime_dir="/run/ringo-installer-runtime"
      mkdir -p "$state_dir" "$runtime_dir"
      chmod 0700 "$runtime_dir"
      rm -f "$state_file" "$state_dir/started"

      layout="jp"
      model="jp106"
      loadkeys jp106 2>/dev/null || true

      has_drm() {
        for c in /dev/dri/card*; do
          [ -c "$c" ] && return 0
        done
        return 1
      }

      while true; do
        export XDG_RUNTIME_DIR="$runtime_dir"
        export WLR_RENDERER="pixman"
        export WLR_LIBINPUT_NO_DEVICES="1"
        export XKB_DEFAULT_LAYOUT="$layout"
        export XKB_DEFAULT_MODEL="$model"
        export RINGO_LIVE_XKB_LAYOUT="$layout"
        export COLORTERM="truecolor"
        rm -f "$state_dir/started"

        if has_drm; then
          set +e
          cage -s -- foot -c ${footConfig} -- \
            ${installerPkg}/bin/ringo-installer \
            --flake-src /etc/ringo-installer/flake-src \
            --state-file "$state_file"
          rc=$?
          set -e
          # cage 自体が DRM 初期化等で起動失敗した場合のみ直接 VT へフォールバック
          if [ "$rc" -ne 0 ] && [ ! -f "$state_dir/started" ] && [ ! -f "$state_file" ]; then
            unset RINGO_LIVE_XKB_LAYOUT COLORTERM
            export TERM="linux"
            ${installerPkg}/bin/ringo-installer \
              --flake-src /etc/ringo-installer/flake-src \
              --state-file "$state_file" || true
          fi
        else
          unset RINGO_LIVE_XKB_LAYOUT COLORTERM
          ${installerPkg}/bin/ringo-installer \
            --flake-src /etc/ringo-installer/flake-src \
            --state-file "$state_file" || true
        fi

        if [ -f "$state_file" ]; then
          next_kb="$(sed -n 's/^keyboard=//p' "$state_file" | head -n1)"
          if [ "$next_kb" = "us" ]; then
            layout="us"
            model="pc105"
            loadkeys us 2>/dev/null || true
          else
            layout="jp"
            model="jp106"
            loadkeys jp106 2>/dev/null || true
          fi
          continue
        fi
        break
      done

      printf '\nRingo OS Installer exited. Run "ringo-installer" to restart, or use this root shell.\n\n'
      exec ${pkgs.bashInteractive}/bin/bash --login
    '';
  };

  # 完全オフライン導入（単独 UEFI/BIOS・デュアルブート UEFI/BIOS）のために
  # ISO 内 Nix ストアへ同梱するパス群。
  # Chromium・Codex・Claude Code・Antigravity（CLI & デスクトップ）は標準ベースクロージャに含まれる。
  preseededStorePaths = [
    # 1. Ringo 標準ベースシステムクロージャ全体 (単独 UEFI/jp + デュアルブート UEFI/GRUB+os-prober +
    #    Legacy BIOS/us 参照機を含め、任意ユーザー・言語・配列・タイムゾーン・単独/デュアルブートで
    #    100% オフライン導入を実現)
    ringo8gbSystem.config.system.build.toplevel
    ringo8gbInstalledUefiJp.config.system.build.toplevel
    ringo8gbInstalledUefiDualBoot.config.system.build.toplevel
    ringo8gbInstalledBiosUs.config.system.build.toplevel

    # 2. ロック済み Flake 入力 (オフライン評価に必須)
    nixpkgs.outPath
    nixpkgs-kernel.outPath
    crane.outPath
    home-manager.outPath
    nix-flatpak.outPath

    # 3. インストーラー本体とクリーン Flake ソース
    installerPkg
    sanitizedFlakeSrc

    # 4. オフライン nix build で新規ホストの軽量 drv (etc/initrd/home-manager/GRUB/Plymouth) を
    #    組み立てるためのビルドツール群 (AMD/Intel マイクロコード・kmod 全出力・ラッパー/XKB 検証含む)
    pkgs.glibcLocales
    pkgs.grub2
    pkgs.grub2_efi
    pkgs.os-prober
    pkgs.efibootmgr
    pkgs.ntfs3g
    pkgs.microcode-amd
    pkgs.microcode-intel
    pkgs.libcap-text-verifier
    pkgs.xkbvalidate
    pkgs.libfido2
    pkgs.stdenvNoCC
    pkgs.stdenv
    pkgs.buildPackages.lndir
    pkgs.buildPackages.texinfo
    pkgs.buildPackages.libxml2.bin
    pkgs.buildPackages.libxml2.dev
    pkgs.buildPackages.nukeReferences
    pkgs.buildPackages.installShellFiles
    pkgs.perl
    pkgs.python3
    pkgs.jq
    pkgs.librsvg
    pkgs.makeWrapper
    pkgs.makeShellWrapper
    pkgs.lz4
    pkgs.zstd
    pkgs.cpio
    pkgs.dosfstools
    pkgs.e2fsprogs
    pkgs.fish
    pkgs.dconf
    pkgs.libxslt
    pkgs.desktop-file-utils
    pkgs.shared-mime-info
    pkgs.gnutar
    pkgs.gzip
    pkgs.xz
    pkgs.bzip2
    pkgs.diffutils
    pkgs.findutils
    pkgs.gawk
    pkgs.gnugrep
    pkgs.gnused
    pkgs.coreutils
    pkgs.util-linux
    pkgs.mkpasswd
    pkgs.nixos-install-tools
    pkgs.babelfish
    pkgs.emptyDirectory
  ]
  ++ pkgs.kmod.all
  ++ ((pkgs.formats.toml { }).generate "ringo-iso-toml-probe.toml" { a = 1; }).nativeBuildInputs;
in
{
  imports = [
    "${modulesPath}/installer/cd-dvd/installation-cd-minimal.nix"
  ];

  # ---- ISO メタデータ & 16 GB USB 最適化 -----------------------------------
  image.baseName = lib.mkForce "ringo-installer-${config.system.nixos.version}-${pkgs.stdenv.hostPlatform.system}";
  isoImage = {
    volumeID = lib.mkForce "RINGO_INSTALLER";
    makeEfiBootable = true;
    makeUsbBootable = true;
    squashfsCompression = "zstd -Xcompression-level 19";
    storeContents = preseededStorePaths;
    grubTheme = lib.mkForce bootArtwork.grubTheme;
    efiSplashImage = lib.mkForce bootArtwork.efiSplashImage;
    splashImage = lib.mkForce bootArtwork.biosSplashImage;
    syslinuxTheme = lib.mkForce bootArtwork.syslinuxTheme;
  };

  # ---- OS ブランド・カーネル・ハードウェア ---------------------------------
  system.nixos = {
    distroName = "Ringo";
    distroId = "ringo";
    vendorName = "Ringo";
    vendorId = "ringo";
  };

  # インストール先と同一の Ringo 専用カーネル (linux-ringo) を共有して squashfs の重複を無くす。
  # ZFS モジュールを無効化しないと最新カーネルで評価が失敗するため外す。
  boot.kernelPackages = lib.mkForce (
    pkgs.localPackages.linux-ringo.passthru.linuxPackages
      or (pkgs.linuxPackagesFor pkgs.localPackages.linux-ringo)
  );
  # linux-ringo は CONFIG_FIREWIRE=n / CONFIG_ATA_SFF=n / CONFIG_SCSI_HPSA=n / CONFIG_FUSION=n /
  # CONFIG_MEGARAID_*=n / CONFIG_SCSI_AACRAID=n / CONFIG_SCSI_SMARTPQI=n でレガシー FireWire・PATA・
  # SFF-SATA およびエンタープライズ RAID/SAS HBA を排除しているため initrd からも除外する (ahci / nvme は維持)。
  boot.initrd.availableKernelModules = lib.genAttrs [
    "ata_piix"
    "ohci1394"
    "sbp2"
    "pata_ali"
    "pata_amd"
    "pata_artop"
    "pata_atiixp"
    "pata_efar"
    "pata_hpt366"
    "pata_hpt37x"
    "pata_hpt3x2n"
    "pata_hpt3x3"
    "pata_it8213"
    "pata_it821x"
    "pata_jmicron"
    "pata_marvell"
    "pata_mpiix"
    "pata_netcell"
    "pata_ns87410"
    "pata_oldpiix"
    "pata_pcmcia"
    "pata_pdc2027x"
    "pata_rz1000"
    "pata_serverworks"
    "pata_sil680"
    "pata_sis"
    "pata_sl82c105"
    "pata_triflex"
    "pata_via"
    "sata_nv"
    "sata_promise"
    "sata_qstor"
    "sata_sil"
    "sata_sis"
    "sata_svw"
    "sata_sx4"
    "sata_uli"
    "sata_via"
    "sata_vsc"
    "hpsa"
    "mptspi"
    "mptfc"
    "mptsas"
    "mptscsih"
    "mptbase"
    "megaraid"
    "megaraid_mbox"
    "megaraid_mm"
    "megaraid_sas"
    "aacraid"
    "smartpqi"
  ] (_: lib.mkForce false);
  boot.supportedFilesystems.zfs = lib.mkForce false;
  boot.kernelModules = [ "ext4" "vfat" "btrfs" "xfs" "exfat" "ntfs3" ];
  boot.consoleLogLevel = 3;
  boot.kernelParams = [
    "quiet"
    "splash"
    "loglevel=3"
    "udev.log_level=3"
    "rd.systemd.show_status=auto"
    "systemd.show_status=auto"
    "vt.global_cursor_default=0"
  ];
  boot.plymouth = {
    enable = true;
    theme = "ringo-installer";
    themePackages = [ bootArtwork.plymouthTheme ];
    logo = bootArtwork.plymouthLogo;
  };

  hardware.enableRedistributableFirmware = true;
  hardware.enableAllFirmware = true;
  hardware.graphics.enable = true;

  # ---- ネットワーク (NetworkManager + wpa_supplicant + nmcli Wi-Fi 対応) ---
  # networking.networkmanager.enable = true が DBus 制御の wpa_supplicant を自動で有効化する。
  networking.hostName = "ringo-installer";
  networking.networkmanager.enable = true;
  networking.networkmanager.wifi.powersave = false;

  # ---- ロケール・フォント・コンソール --------------------------------------
  i18n.defaultLocale = "ja_JP.UTF-8";
  i18n.supportedLocales = [
    "ja_JP.UTF-8/UTF-8"
    "en_US.UTF-8/UTF-8"
  ];
  console = {
    keyMap = lib.mkForce "jp106";
    packages = [ pkgs.terminus_font ];
    font = "${pkgs.terminus_font}/share/consolefonts/ter-u24n.psf.gz";
    colors = [
      "0d1a2a"
      "5b76ff"
      "29ffe3"
      "19d1ff"
      "0a84ff"
      "8966ff"
      "60afff"
      "999ea9"
      "4b63ab"
      "8fa2ff"
      "6dffec"
      "63e0ff"
      "168aff"
      "af97ff"
      "58abff"
      "f3f4f8"
    ];
  };

  fonts = {
    fontconfig = {
      enable = true;
      defaultFonts = {
        monospace = [ "Fira Mono" "Noto Sans Mono CJK JP" ];
        sansSerif = [ "Noto Sans CJK JP" ];
      };
    };
    packages = [
      pkgs.fira-mono
      pkgs.noto-fonts-cjk-sans
    ];
  };

  # ---- Nix 設定 (Flakes 有効) ----------------------------------------------
  nix.settings.experimental-features = [ "nix-command" "flakes" ];

  # ---- クリーン Flake ソース & オフライン入力パス配置 ----------------------
  environment.etc."ringo-installer/flake-src".source = sanitizedFlakeSrc;
  environment.etc."ringo-installer/flake-inputs.env".text = ''
    NIXPKGS_PATH=${nixpkgs.outPath}
    NIXPKGS_KERNEL_PATH=${nixpkgs-kernel.outPath}
    CRANE_PATH=${crane.outPath}
    HOME_MANAGER_PATH=${home-manager.outPath}
    NIX_FLATPAK_PATH=${nix-flatpak.outPath}
  '';

  # ---- ライブ環境パッケージ ------------------------------------------------
  environment.systemPackages = with pkgs; [
    installerPkg
    installerSession
    cage
    foot
    parted
    gptfdisk
    dosfstools
    e2fsprogs
    btrfs-progs
    ntfs3g
    efibootmgr
    os-prober
    util-linux
    curl
    jq
    git
    mkpasswd
    pciutils
    usbutils
    kbd
    iw
    networkmanager
  ];

  # ---- tty1 へ対話型ターミナルインストーラーを自動起動 ---------------------
  # Ctrl+Alt+F2..F6 はレスキュー用の root シェルを維持する。
  systemd.services."getty@tty1".enable = false;
  systemd.services."autovt@tty1".enable = false;

  systemd.services.ringo-installer-ui = {
    description = "Ringo OS Interactive Terminal Installer";
    wantedBy = [ "multi-user.target" ];
    after = [
      "systemd-user-sessions.service"
      "systemd-udev-settle.service"
      "NetworkManager.service"
      "plymouth-quit-wait.service"
    ];
    conflicts = [ "getty@tty1.service" "autovt@tty1.service" ];
    serviceConfig = {
      Type = "idle";
      User = "root";
      PAMName = "login";
      TTYPath = "/dev/tty1";
      TTYReset = true;
      TTYVHangup = true;
      TTYVTDisallocate = true;
      StandardInput = "tty";
      StandardOutput = "tty";
      StandardError = "tty";
      UtmpIdentifier = "tty1";
      UtmpMode = "user";
      Restart = "no";
      ExecStart = "${installerSession}/bin/ringo-installer-session";
    };
  };

  # ISO 上のインストール用途では不要な重めの文書生成を省く。
  documentation.enable = lib.mkForce false;
  documentation.nixos.enable = lib.mkForce false;

  system.stateVersion = "25.05";
}
