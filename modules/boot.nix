# modules/boot.nix — ブートローダーとカーネルの選択。
#
# 起動画面の見た目（Plymouth・静音起動）は ../desktop/ringo/modules/boot-splash.nix が持つ。

{ config, lib, pkgs, ringoInstall ? { }, ... }:

let
  sp = config.ringo.spMode;
  gpuOn = sp.features.amdDualGpu;
  gpuCfg = sp.settings.amdDualGpu;
  gpuVendor = if gpuOn then gpuCfg.gpuVendor else "auto";
  cpuVendor = if gpuOn then gpuCfg.cpuVendor else "auto";
  hiMem = sp.features.highMemoryTuning;
  thpMode = if hiMem then sp.settings.highMemoryTuning.thpMode else "madvise";
  vCfg = sp.settings.virtualisation;
  wantVfio =
    sp.features.virtualisation
    && vCfg.win11VfioEnable
    && (
      vCfg.gpuAccelMode == "vfio-passthrough"
      || (
        vCfg.gpuAccelMode == "auto"
        && gpuOn
        && gpuCfg.dualGpuEnable
        && (vCfg.passthroughGpuPci != "" || gpuCfg.computeGpuPci != "")
      )
    );
  isBios = (ringoInstall.bootMode or "uefi") == "bios";
  isDualBoot = ringoInstall.dualBoot or false;
  efiMountPoint = ringoInstall.efiMountPoint or (if isDualBoot then "/boot/efi" else "/boot");
  grubDev = ringoInstall.grubDevice or null;
  useGrub = isBios || isDualBoot;
in
{
  # 単独 UEFI 導入時は systemd-boot、デュアルブート時 (UEFI/BIOS 共通) または Legacy BIOS 時は
  # GRUB2 (+ os-prober) を使用する。UEFI デュアルブート時は既存 ESP を /boot/efi に共有マウントし、
  # カーネル本体は Ringo ルートの /boot に置くため、100 MiB の Windows ESP でも容量不足にならない。
  boot.loader.systemd-boot = lib.mkIf (!useGrub) {
    enable = true;
    # 起動メニューに残す世代数。modules/maintenance.nix の世代整理もこの数に合わせている。
    configurationLimit = 10;
  };
  boot.loader.efi = lib.mkIf (!isBios) {
    canTouchEfiVariables = true;
    efiSysMountPoint = efiMountPoint;
  };

  boot.loader.grub = lib.mkIf useGrub {
    enable = true;
    efiSupport = !isBios;
    device =
      if !isBios then "nodev"
      else if grubDev != null then grubDev
      else "/dev/sda";
    useOSProber = isDualBoot;
    configurationLimit = 10;
  };

  # デュアルブート時は os-prober が Windows (NTFS) 領域も自動検出できるよう NTFS を有効化。
  boot.supportedFilesystems = lib.mkIf isDualBoot [ "ntfs" ];

  # 単独 OS では 1 秒で高速起動、デュアルブート時は OS 選択の余裕を確保して 5 秒にする。
  boot.loader.timeout = if isDualBoot then 5 else 1;

  # AppImage の binfmt は起動時に必ず使うため、既存の upstream mount を
  # sysinit と一緒に要求する。automount の初回アクセスまで遅らせると、
  # mount monitor の次の処理を待ち、systemd-binfmt → sysinit が約 1 秒止まる。
  systemd.targets.sysinit.wants = [ "proc-sys-fs-binfmt_misc.mount" ];

  # Ringo 専用 Linux 7.4 カーネル v4-gpucc (7.4.0-ringo4-gpucc: 非x86/レガシー切断・LZ4高速起動・tickless EDP省電力・純 C 7 サブシステム & gpucc ビルド対応)。
  boot.kernelPackages =
    pkgs.localPackages.linux-ringo.passthru.linuxPackages
      or (pkgs.linuxPackagesFor pkgs.localPackages.linux-ringo);

  # linux-ringo は CONFIG_FIREWIRE=n / CONFIG_ATA_SFF=n / CONFIG_SCSI_HPSA=n / CONFIG_FUSION=n /
  # CONFIG_MEGARAID_*=n / CONFIG_SCSI_AACRAID=n / CONFIG_SCSI_SMARTPQI=n / v4 旧 SCSI・SATA HBA 無効化により
  # レガシー周辺機器とエンタープライズ RAID/SAS HBA を排除しているため、initrd の必須モジュール候補からも除外する (ahci / nvme は維持)。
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
  ] (_: lib.mkForce false);

  # Wine / Proton / Steam から /dev/ntsync へ直接アクセス可能にする。
  services.udev.extraRules = ''
    KERNEL=="ntsync", MODE="0660", TAG+="uaccess"
  '';

  boot.kernelParams = [
    # デスクトップの応答性を優先するフルプリエンプション。
    "preempt=full"
    # Transparent Huge Pages: 8 GB 既定では madvise、SP 高メモリチューニング時は設定値 (既定 madvise)。
    "transparent_hugepage=${thpMode}"
  ]
  ++ lib.optionals (gpuOn && gpuVendor == "amd" && gpuCfg.disableRunpm) [
    # AMD GPU ランタイム省電力遷移による復帰遅延・ちらつきを回避。
    "amdgpu.runpm=0"
  ]
  ++ lib.optionals (gpuOn && gpuVendor == "amd" && gpuCfg.noSystemMemLimit) [
    # AMD GPU ドライバのシステムメモリ上限を撤廃 (大規模 LLM / ROCm 向け)。
    "amdgpu.no_system_mem_limit=1"
  ]
  ++ lib.optionals (gpuOn && gpuVendor == "intel" && gpuCfg.intelGuCEnable) [
    # 非 Arc Intel iGPU 向け GuC/HuC 有効化および FBC 帯域省電力最適化
    # (Intel Arc 全機種は Ringo GPU-RS によりモダン xe へ自動ルーティング)。
    "i915.enable_guc=3"
    "i915.enable_fbc=1"
  ]
  ++ lib.optionals (gpuOn && gpuVendor == "nvidia") [
    # Wayland コンポジタ向け NVIDIA DRM KMS / フレームバッファ有効化。
    # Ringo GPU バックエンド調停を proprietary へ設定し、nouveau との PCI 競合を防止する。
    "ringo_gpu.nvidia_backend=proprietary"
    "nvidia-drm.modeset=1"
    "nvidia-drm.fbdev=1"
  ]
  ++ lib.optionals (gpuOn && gpuCfg.disablePcieAspm) [
    # PCIe ASPM を無効化して GPU 転送・VFIO 切替時のレイテンシと安定性を改善。
    "pcie_aspm=off"
  ]
  ++ lib.optionals (wantVfio && (cpuVendor == "intel" || cpuVendor == "auto")) [
    "intel_iommu=on"
  ];
}
