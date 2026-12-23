# modules/boot.nix — ブートローダーとカーネルの選択。
#
# 起動画面の見た目（Plymouth・静音起動）は ../desktop/ringo/modules/boot-splash.nix が持つ。

{ config, lib, pkgs, ringoInstall, ... }:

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
  isBios = ringoInstall.bootMode == "bios";
  isDualBoot = ringoInstall.dualBoot or false;
  efiMountPoint = ringoInstall.efiMountPoint or (if isDualBoot then "/boot/efi" else "/boot");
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
      else if ringoInstall.grubDevice != null then ringoInstall.grubDevice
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

  # NixOS 標準の最新メインラインカーネル (nixpkgs の linuxPackages_latest)。
  boot.kernelPackages = pkgs.linuxPackages_latest;

  boot.kernelParams = [
    # デスクトップの応答性を優先するフルプリエンプション。
    "preempt=full"
    # Transparent Huge Pages: 8 GB 既定では madvise、SP 高メモリチューニング時は設定値 (既定 always)。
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
    # Intel GPU の GuC/HuC ファームウェアによる動画支援・スケジューリングを有効化。
    "i915.enable_guc=3"
  ]
  ++ lib.optionals (gpuOn && gpuVendor == "nvidia") [
    # Wayland コンポジタ向け NVIDIA DRM KMS / フレームバッファ有効化。
    "nvidia-drm.modeset=1"
    "nvidia-drm.fbdev=1"
  ]
  ++ lib.optionals (gpuOn && gpuCfg.disablePcieAspm) [
    # PCIe ASPM を無効化して GPU 転送・VFIO 切替時のレイテンシと安定性を改善。
    "pcie_aspm=off"
  ]
  ++ lib.optionals (wantVfio && (cpuVendor == "amd" || cpuVendor == "auto")) [
    "amd_iommu=on"
  ]
  ++ lib.optionals (wantVfio && (cpuVendor == "intel" || cpuVendor == "auto")) [
    "intel_iommu=on"
  ];
}
