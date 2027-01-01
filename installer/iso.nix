# installer/iso.nix — Ringo OS ネットワークインストールメディア (< 1.5 GB・UEFI / Legacy BIOS ハイブリッド ISO)。
#
# 特徴:
# - 起動すると tty1 上で Wayland キオスク (cage + foot, WLR_RENDERER=pixman) により
#   Migu 1M / Fira Mono + 24bit TrueColor のターミナルで対話型インストーラー `ringo-installer` を自動起動。
#   DRM/KMS が使えない環境では Linux VT へ自動フォールバック。
# - キーボード配列選択 (jp / us) に合わせてライブ環境の XKB / コンソール配列を即時切替し、
#   続くネットワーク設定ステップで有線 LAN 確認または Wi-Fi 接続 (nmcli) を案内。
# - 1.5 GB 未満（目標 ~700 MiB、2 GB 以上の USB メディアおよび GitHub Releases 直接配布対応）:
#   - ライブ環境は x86-64 PC 向け厳選ファームウェア + pixman + gitMinimal 版 RNIX + 軽量日本語フォントで構成
#   - 導入先 SSD の `/mnt/nix/store` へ `github:hatake716/ringo/stable` を直接評価・キャッシュ取得
#     （cache.nixos.org + hatake716/ringo@nix-cache + 公式バイナリ展開、RAM tmpfs 非消費）
#   - 単独導入・デュアルブート（GRUB2 + os-prober）両対応

{
  config,
  lib,
  pkgs,
  modulesPath,
  ...
}:

let
  installerPkg = pkgs.localPackages.ringo-installer-rs;
  bootArtwork = import ./boot-artwork.nix { inherit pkgs; };

  # ライブ環境の RNIX ラッパーだけ gitMinimal に差し替え、python3 と git-doc (~70 MiB) を除外する。
  # unwrapped バイナリは共有されるため Rust の再ビルドは発生しない。
  rnixInstaller = pkgs.localPackages.rnix.override {
    git = pkgs.gitMinimal;
  };

  # x86-64 PC のライブ起動・Wi-Fi・有線 LAN・Bluetooth・Intel/AMD 表示 KMS に必要な
  # ファームウェアだけを残し、ARM SoC・データセンター NIC・NVIDIA CUDA/GSP 等を除外する。
  dropFirmwareEntries = [
    "qcom"
    "nvidia"
    "mrvl"
    "mellanox"
    "netronome"
    "dpaa2"
    "qed"
    "cxgb4"
    "liquidio"
    "ti-connectivity"
    "nxp"
    "cirrus"
    "ti"
    "cnm"
    "amphion"
    "meson"
    "rockchip"
    "arm"
    "renesas"
    "imx"
    "s5p-mfc"
    "qlogic"
    "cavium"
    "chelsio"
    "cis"
    "marvell"
    "myricom"
    "netxen"
    "slicoss"
    "vxge"
    "phanfw.bin.zst"
  ];

  curatedPcFirmware = pkgs.runCommandLocal "ringo-installer-pc-firmware" { } ''
    mkdir -p "$out/lib/firmware"
    cp -a "${pkgs.linux-firmware}/lib/firmware/." "$out/lib/firmware/"
    chmod -R u+w "$out"
    for entry in ${lib.escapeShellArgs dropFirmwareEntries}; do
      rm -rf "$out/lib/firmware/$entry"
    done
    # 除外したディレクトリを参照する壊れたシンボリックリンクも除去する
    # (hardware.firmware の compressFirmwareZstd が broken symlink 検査を行うため必須)
    find -L "$out/lib/firmware" -type l -delete
    test -z "$(find -L "$out/lib/firmware" -type l)"
    test -d "$out/lib/firmware/intel/iwlwifi"
    test -d "$out/lib/firmware/amdgpu"
    test -d "$out/lib/firmware/i915"
  '';

  # ライブターミナル (foot) 用の軽量日本語等幅フォント (Migu 1M Regular/Bold のみ)。
  installerJpFont = pkgs.runCommandLocal "ringo-installer-jp-font" { } ''
    mkdir -p "$out/share/fonts/truetype/migu"
    for f in $(find "${pkgs.migu}" -type f -name 'migu-1m-*.ttf' | sort); do
      cp -a "$f" "$out/share/fonts/truetype/migu/"
    done
    test -n "$(ls -A "$out/share/fonts/truetype/migu")"
  '';

  # Ringo ダーク配色 (tuigreet の #0d1a2a + 5 色プリズム) と日本語フォントを備えた foot 設定。
  footConfig = pkgs.writeText "ringo-installer-foot.ini" ''
    [main]
    term=xterm-256color
    font=Fira Mono:size=12,Migu 1M:size=12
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
            --state-file "$state_file"
          rc=$?
          set -e
          # cage 自体が DRM 初期化等で起動失敗した場合のみ直接 VT へフォールバック
          if [ "$rc" -ne 0 ] && [ ! -f "$state_dir/started" ] && [ ! -f "$state_file" ]; then
            unset RINGO_LIVE_XKB_LAYOUT COLORTERM
            export TERM="linux"
            ${installerPkg}/bin/ringo-installer \
              --state-file "$state_file" || true
          fi
        else
          unset RINGO_LIVE_XKB_LAYOUT COLORTERM
          ${installerPkg}/bin/ringo-installer \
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
in
{
  # installation-cd-base.nix / profiles/base.nix 由来の重量ツール (vim/xfs/cifs/w3m/testdisk 等) を省き、
  # iso-image.nix + minimal.nix + installation-device.nix でスリムなライブ環境を構成する。
  imports = [
    "${modulesPath}/installer/cd-dvd/iso-image.nix"
    "${modulesPath}/profiles/minimal.nix"
    "${modulesPath}/profiles/installation-device.nix"
  ];

  # ---- ISO メタデータ & 1.5 GB 未満ネットインストール構成 ------------------
  image.baseName = lib.mkForce "ringo-installer-${config.system.nixos.version}-${pkgs.stdenv.hostPlatform.system}";
  isoImage = {
    volumeID = lib.mkForce "RINGO_INSTALLER";
    makeEfiBootable = true;
    makeUsbBootable = true;
    squashfsCompression = "zstd -Xcompression-level 19";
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

  swapDevices = lib.mkImageMediaOverride [ ];
  fileSystems = lib.mkImageMediaOverride config.lib.isoFileSystems;
  boot.initrd.luks.devices = lib.mkImageMediaOverride { };

  # インストール先と同一の Ringo 専用カーネル (linux-ringo) を使用する。
  # ZFS モジュールを無効化しないと最新カーネルで評価が失敗するため外す。
  boot.kernelPackages = lib.mkForce (
    pkgs.localPackages.linux-ringo.passthru.linuxPackages
      or (pkgs.linuxPackagesFor pkgs.localPackages.linux-ringo)
  );
  # linux-ringo は CONFIG_FIREWIRE=n / CONFIG_ATA_SFF=n / CONFIG_SCSI_HPSA=n / CONFIG_FUSION=n /
  # CONFIG_MEGARAID_*=n / CONFIG_SCSI_AACRAID=n / CONFIG_SCSI_SMARTPQI=n でレガシー FireWire・PATA・
  # SFF-SATA およびエンタープライズ RAID/SAS HBA を排除しているため initrd からも除外する。
  # enableAllHardware = false のもとで USB / SD / 仮想環境起動に必要なモジュールは明示維持する。
  boot.initrd.availableKernelModules =
    (lib.genAttrs [
      "usb_storage"
      "sdhci_pci"
      "xhci-pci-renesas"
      "virtio_pci"
      "virtio_blk"
      "virtio_scsi"
      "virtio_net"
      "virtio_console"
      "hv_storvsc"
      "vmw_pvscsi"
    ] (_: true))
    // (lib.genAttrs [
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
      "aic7xxx"
      "aic79xx"
      "aic94xx"
      "sym53c8xx"
      "3w-9xxx"
      "3w-sas"
      "BusLogic"
      "advansys"
      "initio"
      "a100u2w"
      "dmx3191d"
      "dc395x"
      "am53c974"
      "wd719x"
      "arcmsr"
      "esas2r"
      "mvsas"
      "pm8001"
      "isci"
      "ipr"
      "snic"
      "qla2xxx"
      "qla4xxx"
      "qla1280"
      "lpfc"
      "bfa"
      "bnx2i"
      "bnx2fc"
      "sata_sil24"
      "sata_acard_ahci"
    ] (_: lib.mkForce false));
  boot.supportedFilesystems = {
    ext4 = true;
    vfat = true;
    btrfs = true;
    ntfs = true;
    exfat = true;
    zfs = lib.mkForce false;
  };
  boot.kernelModules = [ "ext4" "vfat" "btrfs" "xfs" "exfat" "ntfs3" ];
  boot.consoleLogLevel = 0;
  boot.kernelParams = [
    "quiet"
    "splash"
    "rd.udev.log_level=3"
    "udev.log_level=3"
    "rd.systemd.show_status=false"
    "systemd.show_status=false"
    "plymouth.ignore-serial-consoles"
    "vt.global_cursor_default=0"
  ];
  boot.loader.grub.memtest86.enable = lib.mkForce false;
  boot.plymouth = {
    enable = true;
    theme = "ringo-installer";
    themePackages = [ bootArtwork.plymouthTheme ];
    logo = bootArtwork.plymouthLogo;
  };

  hardware.enableAllHardware = lib.mkForce false;
  hardware.enableAllFirmware = lib.mkForce false;
  hardware.enableRedistributableFirmware = lib.mkForce false;
  hardware.firmware = lib.mkForce [
    curatedPcFirmware
    pkgs.wireless-regdb
  ];
  # cage は WLR_RENDERER=pixman で動作するため mesa / llvm (~182 MiB) をライブ環境へ同梱しない。
  hardware.graphics.enable = lib.mkForce false;

  # 8 GB RAM 環境での Flake 評価・展開に備えて zram スワップを有効化する。
  zramSwap = {
    enable = true;
    algorithm = "lz4";
    memoryPercent = 100;
  };

  # ---- ネットワーク (NetworkManager + wpa_supplicant + nmcli Wi-Fi + NTP) ---
  networking.hostName = "ringo-installer";
  networking.networkmanager.enable = true;
  networking.networkmanager.wifi.powersave = false;
  services.timesyncd.enable = true;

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
        monospace = [ "Fira Mono" "Migu 1M" ];
        sansSerif = [ "Migu 1M" ];
      };
    };
    packages = [
      pkgs.fira-mono
      installerJpFont
    ];
  };

  # ---- Nix 設定 (RNIX gitMinimal + Flakes + 公開バイナリキャッシュ) ------
  nix.package = lib.mkForce rnixInstaller;
  nix.channel.enable = lib.mkForce false;
  system.installer.channel.enable = lib.mkForce false;
  nix.registry = lib.mkForce { };
  nix.nixPath = lib.mkForce [ ];
  nix.settings = {
    experimental-features = [ "nix-command" "flakes" ];
    extra-substituters = [
      "https://github.com/hatake716/ringo/releases/download/nix-cache"
    ];
    extra-trusted-public-keys = [
      "ringo-cache-1:TxVMv+0+vwiJc53NRkX8wsuT8vz7XOYOiZPqjZD3FUo="
    ];
    fallback = true;
    max-jobs = 1;
    cores = 4;
    http-connections = 10;
    download-buffer-size = 33554432;
  };
  programs.git.enable = lib.mkForce false;
  system.tools.nixos-rebuild.enable = lib.mkForce false;
  system.tools.nixos-option.enable = lib.mkForce false;
  system.tools.nixos-version.enable = lib.mkForce false;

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
    util-linux
    curl
    jq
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
      LimitNOFILE = 65536;
      ExecStart = "${installerSession}/bin/ringo-installer-session";
    };
  };

  # ISO 上のインストール用途では不要な重めの文書生成をすべて省く。
  documentation.enable = lib.mkForce false;
  documentation.nixos.enable = lib.mkForce false;
  documentation.man.enable = lib.mkForce false;
  documentation.doc.enable = lib.mkForce false;
  documentation.info.enable = lib.mkForce false;

  system.stateVersion = "25.05";
}
