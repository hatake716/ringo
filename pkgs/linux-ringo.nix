# Ringo 専用 Linux 7.4 カーネル v3 (`linux-ringo`, `7.4.0-ringo3`)
#
# - ベース: Linux 7.4 (公式 mainline tarball)
# - 特化目的: ゲームプレイ・デスクトップアプリケーションの低レイテンシ応答性
# - CPU 要件: Windows 11 対応 Intel (第 8 世代以降) / AMD (Zen+/Zen 2 以降) の
#   x86-64-v3 ISA ベースラインに限定し、それ以前のハードウェア互換性を排除
# - スケジューラ: BORE 7.2 を純 Rust 数学最適化で書き直したインカーネル実装
#   (`kernel/sched/bore_core.rs` + `kernel/sched/bore_rs.rs`) を `CONFIG_RUST=y`
#   で vmlinux へ直接組み込み (`kernel/sched/bore.c` は存在しない)
# - GPU サブシステム (Ringo GPU-RS v3):
#   - インカーネル純 Rust 実装 (`drivers/gpu/ringo_gpu_core.rs` + `drivers/gpu/ringo_gpu_rs.rs`)
#     による 3 社世代アービタ・バックエンド調停・連続 Lipschitz BORE-GPU Fair スケジューラ
#   - AMD Radeon RX 7000 番台以降 (RDNA3 / GFX11・RDNA4 / GFX12+、レガシー DCE/GCN/Radeon 排除)
#   - NVIDIA GeForce RTX 3000 番台以降 (Ampere / Ada / Blackwell、Linux 7.4 公式 Rust
#     `nova-core`/`nova-drm` 有効化 + KMS 安全バックエンド調停)
#   - Intel Arc 全機種 (`xe` 統一＋UMA/GuC 最適化) および Win11 世代 Intel 内蔵 GPU
#     Gen9.5–12 (`i915` 優先度/RPS/LLC Ring/busywait/waitboost 最適化)
{
  lib,
  fetchurl,
  buildLinux,
  runCommand,
  python3,
  llvmPackages,
  fastDevBuild ? false,
  ...
}@args:

let
  version = "7.4.0";
  srcVersion = "7.4";
  localVersion = "-ringo3";
  modDirVersion = "${version}${localVersion}";

  src = fetchurl {
    url = "mirror://kernel/linux/kernel/v7.x/linux-${srcVersion}.tar.xz";
    hash = "sha256-WeSkSScQEgwru7QwiiMBN9QOXDrd/aZW70QxU/AsXbY=";
  };

  # Ringo v3 Rust カーネルコンポーネント群 (BORE-RS / GPU-RS / NTSYNC-RS /
  # ZRAM-RS / POWER-RS / BORE-IO / NET-RS) のソース計 28 ファイルを、
  # configfile / kernel の双方へ同一内容で注入する決定的 unified diff パッチとして生成する。
  ringoRsFilesPatch = runCommand "ringo-rs-files.patch" {
    nativeBuildInputs = [ python3 ];
  } ''
    python3 - <<'PY' > "$out"
    from pathlib import Path

    files = [
        ("include/linux/sched/bore.h", "${./linux-ringo/c/bore.h}"),
        ("kernel/sched/bore_ffi.c", "${./linux-ringo/c/bore_ffi.c}"),
        ("kernel/sched/bore_core.rs", "${./linux-ringo/src/core.rs}"),
        ("kernel/sched/bore_rs.rs", "${./linux-ringo/src/bore_rs.rs}"),
        ("include/linux/ringo_gpu.h", "${./linux-ringo/c/ringo_gpu.h}"),
        ("drivers/gpu/ringo_gpu_ffi.c", "${./linux-ringo/c/ringo_gpu_ffi.c}"),
        ("drivers/gpu/ringo_gpu_core.rs", "${./linux-ringo/src/gpu_core.rs}"),
        ("drivers/gpu/ringo_gpu_rs.rs", "${./linux-ringo/src/gpu_rs.rs}"),
        ("include/linux/ringo_ntsync.h", "${./linux-ringo/c/ringo_ntsync.h}"),
        ("drivers/misc/ntsync_ringo_ffi.c", "${./linux-ringo/c/ntsync_ringo_ffi.c}"),
        ("drivers/misc/ntsync_core.rs", "${./linux-ringo/src/ntsync_core.rs}"),
        ("drivers/misc/ntsync_rs.rs", "${./linux-ringo/src/ntsync_rs.rs}"),
        ("include/linux/ringo_zram.h", "${./linux-ringo/c/ringo_zram.h}"),
        ("drivers/block/ringo_zram_ffi.c", "${./linux-ringo/c/ringo_zram_ffi.c}"),
        ("drivers/block/zram_core.rs", "${./linux-ringo/src/zram_core.rs}"),
        ("drivers/block/ringo_zram_rs.rs", "${./linux-ringo/src/zram_rs.rs}"),
        ("include/linux/ringo_power.h", "${./linux-ringo/c/ringo_power.h}"),
        ("drivers/cpuidle/governors/ringo_power_ffi.c", "${./linux-ringo/c/ringo_power_ffi.c}"),
        ("drivers/cpuidle/governors/power_core.rs", "${./linux-ringo/src/power_core.rs}"),
        ("drivers/cpuidle/governors/ringo_power_rs.rs", "${./linux-ringo/src/power_rs.rs}"),
        ("include/linux/ringo_io.h", "${./linux-ringo/c/ringo_io.h}"),
        ("block/bore_io_ffi.c", "${./linux-ringo/c/bore_io_ffi.c}"),
        ("block/io_core.rs", "${./linux-ringo/src/io_core.rs}"),
        ("block/bore_io_rs.rs", "${./linux-ringo/src/io_rs.rs}"),
        ("include/linux/ringo_net.h", "${./linux-ringo/c/ringo_net.h}"),
        ("net/sched/ringo_net_ffi.c", "${./linux-ringo/c/ringo_net_ffi.c}"),
        ("net/sched/net_core.rs", "${./linux-ringo/src/net_core.rs}"),
        ("net/sched/ringo_net_rs.rs", "${./linux-ringo/src/net_rs.rs}"),
    ]

    for dst_rel, src_path in files:
        content = Path(src_path).read_text(encoding="utf-8")
        if not content.endswith("\n"):
            content += "\n"
        lines = content.splitlines(keepends=True)
        print(f"diff --git a/{dst_rel} b/{dst_rel}")
        print("new file mode 100644")
        print("--- /dev/null")
        print(f"+++ b/{dst_rel}")
        print(f"@@ -0,0 +1,{len(lines)} @@")
        for line in lines:
            print("+" + line, end="")
    PY
  '';
in
buildLinux (
  (removeAttrs args [
    "runCommand"
    "python3"
    "fetchurl"
    "buildLinux"
    "llvmPackages"
    "fastDevBuild"
  ])
  // {
    pname = "linux-ringo";
    inherit version modDirVersion src;
    enableCommonConfig = true;
    ignoreConfigErrors = false;
    extraMakeFlags = [
      "LLVM_IAS=1"
      "LLVM_LINK=${llvmPackages.llvm}/bin/llvm-link"
    ];

    kernelPatches = [
      {
        name = "ringo-rs-files";
        patch = ringoRsFilesPatch;
      }
      {
        name = "ringo-win11-x86-64-v3-cpu";
        patch = ./linux-ringo/patches/0001-ringo-win11-x86-64-v3-cpu.patch;
      }
      {
        name = "ringo-bore-rs-hooks";
        patch = ./linux-ringo/patches/0002-ringo-bore-rs-hooks.patch;
      }
      {
        name = "ringo-gpu-rs-drivers";
        patch = ./linux-ringo/patches/0003-ringo-gpu-rs-drivers.patch;
      }
      {
        name = "ringo-cross-lto-rust";
        patch = ./linux-ringo/patches/0004-ringo-cross-lto-rust.patch;
      }
      {
        name = "ringo-ntsync-rs";
        patch = ./linux-ringo/patches/0005-ringo-ntsync-rs.patch;
      }
      {
        name = "ringo-zram-rs";
        patch = ./linux-ringo/patches/0006-ringo-zram-rs.patch;
      }
      {
        name = "ringo-power-rs";
        patch = ./linux-ringo/patches/0007-ringo-power-rs.patch;
      }
      {
        name = "ringo-bore-io-rs";
        patch = ./linux-ringo/patches/0008-ringo-bore-io-rs.patch;
      }
      {
        name = "ringo-net-rs";
        patch = ./linux-ringo/patches/0009-ringo-net-rs.patch;
      }
    ];

    structuredExtraConfig = with lib.kernel; {
      ## ---- カーネル識別子 ---------------------------------------------------
      LOCALVERSION = lib.mkForce (freeform localVersion);
      LOCALVERSION_AUTO = lib.mkForce no;

      ## ---- Clang + LLD ThinLTO & Rust inline helpers (v2) ------------------
      LTO_NONE = lib.mkForce (if fastDevBuild then yes else no);
      LTO_CLANG_THIN = lib.mkForce (if fastDevBuild then (option no) else yes);
      RUST_INLINE_HELPERS = lib.mkForce (if fastDevBuild then (option no) else yes);
      GCC_PLUGINS = lib.mkForce (option no);

      ## ---- Rust サポート・BORE-RS スケジューラ & Ringo GPU-RS (v2) ----------
      RUST = lib.mkForce yes;
      SCHED_BORE = lib.mkForce yes;
      MIN_BASE_SLICE_NS = lib.mkForce (freeform "2000000");
      DRM = lib.mkForce yes;
      RINGO_GPU_RS = lib.mkForce yes;
      NTSYNC_RINGO_RS = lib.mkForce yes;
      ZRAM = lib.mkForce module;
      ZRAM_BACKEND_LZ4 = lib.mkForce yes;
      ZRAM_BACKEND_ZSTD = lib.mkForce yes;
      ZRAM_MULTI_COMP = lib.mkForce yes;
      ZRAM_TRACK_ENTRY_ACTIME = lib.mkForce yes;
      RINGO_ZRAM_RS = lib.mkForce yes;
      RINGO_POWER_RS = lib.mkForce yes;
      IOSCHED_BORE_RS = lib.mkForce yes;
      RINGO_NET_RS = lib.mkForce yes;

      ## ---- ゲームプレイ・低レイテンシ応答性 --------------------------------
      PREEMPT = lib.mkForce yes;
      PREEMPT_LAZY = lib.mkForce no;
      PREEMPT_DYNAMIC = lib.mkForce yes;

      HZ_1000 = lib.mkForce yes;
      HZ = lib.mkForce (freeform "1000");

      # NO_HZ_FULL によるコンテキスト追跡の syscall オーバーヘッドを避け、
      # 低レイテンシかつ安定した NO_HZ_IDLE + 高速 RCU boost 構成にする。
      NO_HZ_IDLE = lib.mkForce yes;
      NO_HZ_FULL = lib.mkForce no;
      RCU_LAZY = lib.mkForce (option no);
      RCU_EXPERT = lib.mkForce yes;
      RCU_BOOST = lib.mkForce yes;
      RCU_BOOST_DELAY = lib.mkForce (freeform "0");
      RCU_EXP_KTHREAD = lib.mkForce yes;

      CPU_IDLE_GOV_TEO = lib.mkForce yes;
      SCHED_MC_PRIO = lib.mkForce yes;
      INTEL_HFI_THERMAL = lib.mkForce yes;
      X86_AMD_PSTATE = lib.mkForce yes;
      X86_INTEL_PSTATE = lib.mkForce yes;
      AMD_3D_VCACHE = lib.mkForce yes;

      # Wine / Proton / Windows ゲーム同期プリミティブ・32bit 互換・futex
      NTSYNC = lib.mkForce yes;
      IA32_EMULATION = lib.mkForce yes;
      FUTEX = lib.mkForce yes;
      FUTEX_PI = lib.mkForce yes;

      # メモリ回収応答性・最適化
      LRU_GEN = lib.mkForce yes;
      LRU_GEN_ENABLED = lib.mkForce yes;
      CC_OPTIMIZE_FOR_PERFORMANCE = lib.mkForce yes;

      # 低レイテンシネットワーク (BBR + FQ / CAKE) と NVMe/I/O スケジューラ
      TCP_CONG_BBR = lib.mkForce yes;
      DEFAULT_BBR = lib.mkForce yes;
      NET_SCH_FQ = lib.mkForce yes;
      NET_SCH_CAKE = lib.mkForce module;
      MQ_IOSCHED_KYBER = lib.mkForce yes;
      MQ_IOSCHED_DEADLINE = lib.mkForce yes;

      # 現代 x86-64 割り込み最適化
      X86_X2APIC = lib.mkForce yes;
      X86_FRED = lib.mkForce yes;
      X86_POSTED_MSI = lib.mkForce yes;

      ## ---- Windows 11 対応 CPU 限定 (x86-64-v3) & レガシー互換排除 ---------
      X86_64_WIN11 = lib.mkForce yes;
      X86_NATIVE_CPU = lib.mkForce no;

      EXPERT = lib.mkForce yes;
      PROCESSOR_SELECT = lib.mkForce yes;
      CPU_SUP_INTEL = lib.mkForce yes;
      CPU_SUP_AMD = lib.mkForce yes;
      CPU_SUP_HYGON = lib.mkForce no;
      CPU_SUP_CENTAUR = lib.mkForce no;
      CPU_SUP_ZHAOXIN = lib.mkForce no;

      # レガシー vsyscall エミュレーション排除
      LEGACY_VSYSCALL_NONE = lib.mkForce yes;
      X86_VSYSCALL_EMULATION = lib.mkForce no;

      # レガシーバス / ポート / フロッピー / PATA / AGP 排除
      # (SATA AHCI および NVMe は維持)
      PCCARD = lib.mkForce no;
      SCSI_LOWLEVEL_PCMCIA = lib.mkForce (option no);
      PARPORT = lib.mkForce no;
      FIREWIRE = lib.mkForce no;
      BLK_DEV_FD = lib.mkForce no;
      AGP = lib.mkForce no;
      ATA_SFF = lib.mkForce no;
      ATA_BMDMA = lib.mkForce (option no);

      ## ---- モダン GPU (RX 7000+ / RTX 3000+ Nova Rust / Intel Arc Xe) ------
      # AMD Radeon RX 7000 番台以降 (RDNA3 GFX11 / RDNA4 GFX12+・DCN・ROCm/HSA)
      DRM_AMDGPU = lib.mkForce module;
      DRM_AMD_DC = lib.mkForce yes;
      DRM_AMD_DC_DCE = lib.mkForce no;
      DRM_AMDGPU_SI = lib.mkForce no;
      DRM_AMDGPU_CIK = lib.mkForce no;
      DRM_AMD_DC_SI = lib.mkForce (option no);
      DRM_AMDGPU_USERPTR = lib.mkForce yes;
      HSA_AMD = lib.mkForce yes;

      # NVIDIA GeForce RTX 3000 番台以降 (Linux 7.4 公式 Rust Nova + KMS 安全フォールバック)
      NOVA_CORE = lib.mkForce module;
      DRM_NOVA = lib.mkForce module;
      DRM_NOUVEAU = lib.mkForce module;
      DRM_NOUVEAU_SVM = lib.mkForce (option yes);
      DRM_NOUVEAU_CH7006 = lib.mkForce (option no);
      DRM_NOUVEAU_SIL164 = lib.mkForce (option no);

      # Intel Arc 全機種 (`xe` 統一) および Win11 Intel iGPU Gen9.5–12 (`i915` 最適化)
      DRM_XE = lib.mkForce module;
      DRM_XE_DISPLAY = lib.mkForce yes;
      DRM_XE_DP_TUNNEL = lib.mkForce (option yes);
      DRM_XE_GPUSVM = lib.mkForce (option yes);
      DRM_XE_PREEMPT_TIMEOUT = lib.mkForce (freeform "100000");
      DRM_I915 = lib.mkForce module;
      DRM_I915_PREEMPT_TIMEOUT = lib.mkForce (freeform "100");
      DRM_I915_MAX_REQUEST_BUSYWAIT = lib.mkForce (freeform "12000");

      # 古い GPU / レガシー fbdev ドライバ排除 (simpledrm / FB_EFI / virtio-gpu は維持)
      DRM_RADEON = lib.mkForce no;
      DRM_GMA500 = lib.mkForce no;
      FB_VESA = lib.mkForce no;
      FB_NVIDIA = lib.mkForce no;
      FB_NVIDIA_I2C = lib.mkForce (option no);
      FB_RIVA = lib.mkForce no;
      FB_RIVA_I2C = lib.mkForce (option no);
      FB_ATY = lib.mkForce no;
      FB_ATY_CT = lib.mkForce (option no);
      FB_ATY_GX = lib.mkForce (option no);
      FB_SAVAGE = lib.mkForce no;
      FB_SAVAGE_I2C = lib.mkForce (option no);
      FB_SAVAGE_ACCEL = lib.mkForce (option no);
      FB_SIS = lib.mkForce no;
      FB_SIS_300 = lib.mkForce (option no);
      FB_SIS_315 = lib.mkForce (option no);
      FB_3DFX = lib.mkForce no;
      FB_3DFX_ACCEL = lib.mkForce (option no);

      # レガシー音声・ネットワーク・産業機器・staging・Xen 排除
      # (KVM / VFIO / VirtIO / Looking Glass は維持)
      SND_OSSEMUL = lib.mkForce no;
      SOUND_OSS_CORE = lib.mkForce (option no);
      SND_ISA = lib.mkForce (option no);
      SND_PCMCIA = lib.mkForce (option no);
      SND_FIREWIRE = lib.mkForce (option no);
      FDDI = lib.mkForce no;
      ARCNET = lib.mkForce no;
      HIPPI = lib.mkForce (option no);
      ATM = lib.mkForce no;
      ISDN = lib.mkForce (option no);
      HAMRADIO = lib.mkForce (option no);
      GAMEPORT = lib.mkForce no;
      # レガシー 15-pin ゲームポートジョイスティック (GAMEPORT を select する)
      # 現代の USB / Bluetooth ゲームパッド (HID) はすべて維持される。
      JOYSTICK_ANALOG = lib.mkForce no;
      JOYSTICK_A3D = lib.mkForce no;
      JOYSTICK_ADI = lib.mkForce no;
      JOYSTICK_COBRA = lib.mkForce no;
      JOYSTICK_GF2K = lib.mkForce no;
      JOYSTICK_GRIP = lib.mkForce no;
      JOYSTICK_GRIP_MP = lib.mkForce no;
      JOYSTICK_GUILLEMOT = lib.mkForce no;
      JOYSTICK_INTERACT = lib.mkForce no;
      JOYSTICK_SIDEWINDER = lib.mkForce no;
      JOYSTICK_TMDC = lib.mkForce no;
      JOYSTICK_JOYDUMP = lib.mkForce no;
      INFINIBAND = lib.mkForce no;
      INFINIBAND_IPOIB = lib.mkForce (option no);
      INFINIBAND_IPOIB_CM = lib.mkForce (option no);
      COMEDI = lib.mkForce no;
      STAGING = lib.mkForce no;
      STAGING_MEDIA = lib.mkForce (option no);
      XEN = lib.mkForce no;

      # 802.11ac 未満のレガシー無線 LAN ドライバ排除
      # (IWLWIFI / RTW88 / RTW89 / MT76 / ATH10K-12K / BRCMFMAC は維持)
      IWL4965 = lib.mkForce no;
      IWL3945 = lib.mkForce no;
      B43 = lib.mkForce no;
      B43LEGACY = lib.mkForce no;
      ATH5K = lib.mkForce no;
      WLAN_VENDOR_ATMEL = lib.mkForce no;
      WLAN_VENDOR_CISCO = lib.mkForce (option no);
      WLAN_VENDOR_INTERSIL = lib.mkForce no;
      WLAN_VENDOR_ZYDAS = lib.mkForce no;
      WLAN_VENDOR_ADMTEK = lib.mkForce no;

      # アナログ/デジタル TV・ラジオ・SDR 排除 (UVC/v4l2loopback カメラ支援は維持)
      MEDIA_SUPPORT_FILTER = lib.mkForce yes;
      MEDIA_CAMERA_SUPPORT = lib.mkForce yes;
      MEDIA_ANALOG_TV_SUPPORT = lib.mkForce no;
      MEDIA_DIGITAL_TV_SUPPORT = lib.mkForce no;
      MEDIA_RADIO_SUPPORT = lib.mkForce no;
      MEDIA_SDR_SUPPORT = lib.mkForce no;
      MEDIA_ATTACH = lib.mkForce (option no);
      MEDIA_PCI_SUPPORT = lib.mkForce no;
      MEDIA_PLATFORM_SUPPORT = lib.mkForce no;
      V4L_PLATFORM_DRIVERS = lib.mkForce (option no);
      V4L_MEM2MEM_DRIVERS = lib.mkForce (option no);
      MEDIA_SUBDRV_AUTOSELECT = lib.mkForce no;
      USB_VIDEO_CLASS = lib.mkForce module;
      VIDEO_DEV = lib.mkForce module;

      ## ---- ビルド高速化・モジュールスリム化 --------------------------------
      # XZ より高速な ZSTD モジュール圧縮へ切り替え、不要な DWARF/BTF 生成を削減
      MODULE_COMPRESS_XZ = lib.mkForce no;
      MODULE_COMPRESS_ZSTD = lib.mkForce yes;

      DEBUG_INFO_NONE = lib.mkForce yes;
      DEBUG_INFO = lib.mkForce (option no);
      DEBUG_INFO_DWARF_TOOLCHAIN_DEFAULT = lib.mkForce (option no);
      DEBUG_INFO_REDUCED = lib.mkForce (option no);
      DEBUG_INFO_BTF = lib.mkForce (option no);
      DEBUG_INFO_BTF_MODULES = lib.mkForce (option no);
      DEBUG_INFO_BTF_INLINE = lib.mkForce (option no);
      GDB_SCRIPTS = lib.mkForce (option no);
      NET_SCH_BPF = lib.mkForce (option no);
      SCHED_CLASS_EXT = lib.mkForce (option no);

      # 組込み/産業向けサブシステム (PC の USB HID / Audio / GPU / hwmon は維持)
      MTD = lib.mkForce no;
      MTD_COMPLEX_MAPPINGS = lib.mkForce (option no);
      MTD_TESTS = lib.mkForce (option no);
      USB_GADGET = lib.mkForce no;
      USB_DWC2_DUAL_ROLE = lib.mkForce (option no);
      USB_DWC3_DUAL_ROLE = lib.mkForce (option no);
      U_SERIAL_CONSOLE = lib.mkForce (option no);
      IIO = lib.mkForce no;
      INPUT_TOUCHSCREEN = lib.mkForce no;
      HID_MULTITOUCH = lib.mkForce module;

      # エンタープライズ RAID / FC / SAS HBA 排除 (NVMe / AHCI / mdraid は維持)
      MEGARAID_NEWGEN = lib.mkForce no;
      MEGARAID_LEGACY = lib.mkForce (option no);
      MEGARAID_SAS = lib.mkForce (option no);
      FUSION = lib.mkForce no;
      SCSI_SAS_ATA = lib.mkForce (option no);
      SCSI_FC_ATTRS = lib.mkForce (option no);
      SCSI_SAS_ATTRS = lib.mkForce (option no);
      SCSI_MPT3SAS = lib.mkForce (option no);
      SCSI_AACRAID = lib.mkForce (option no);
      SCSI_HPSA = lib.mkForce (option no);
      SCSI_SMARTPQI = lib.mkForce (option no);

      # クラスタ・旧式ファイルシステム排除 (ext4/btrfs/xfs/f2fs/vfat/exfat/ntfs3/fuse/overlay/squashfs/cifs/nfs/9p/hfsplus は維持)
      CEPH_FS = lib.mkForce no;
      CEPH_FSCACHE = lib.mkForce (option no);
      CEPH_FS_POSIX_ACL = lib.mkForce (option no);
      OCFS2_FS = lib.mkForce no;
      GFS2_FS = lib.mkForce no;
      JFS_FS = lib.mkForce no;
      JFS_POSIX_ACL = lib.mkForce (option no);
      JFS_SECURITY = lib.mkForce (option no);
      NILFS2_FS = lib.mkForce no;
      MINIX_FS = lib.mkForce no;
      AFS_FS = lib.mkForce no;
      BCACHEFS_FS = lib.mkForce (option no);
      HFS_FS = lib.mkForce (option no);
      UFS_FS = lib.mkForce (option no);
      SYSV_FS = lib.mkForce (option no);
      ROMFS_FS = lib.mkForce (option no);
      CRAMFS = lib.mkForce (option no);

      # レガシー / データセンター向け NIC ベンダー排除
      # (Intel / Realtek / Aquantia / Marvell / Broadcom / Atheros / AMD / ASIX / Qualcomm / Microsoft / MediaTek は維持)
      NET_VENDOR_3COM = lib.mkForce (option no);
      NET_VENDOR_8390 = lib.mkForce (option no);
      NET_VENDOR_ADAPTEC = lib.mkForce (option no);
      NET_VENDOR_ADI = lib.mkForce (option no);
      NET_VENDOR_AGERE = lib.mkForce (option no);
      NET_VENDOR_ALACRITECH = lib.mkForce (option no);
      NET_VENDOR_ALIBABA = lib.mkForce (option no);
      NET_VENDOR_AMAZON = lib.mkForce (option no);
      NET_VENDOR_ARC = lib.mkForce (option no);
      NET_VENDOR_BROCADE = lib.mkForce (option no);
      NET_VENDOR_CADENCE = lib.mkForce (option no);
      NET_VENDOR_CAVIUM = lib.mkForce (option no);
      NET_VENDOR_CHELSIO = lib.mkForce (option no);
      NET_VENDOR_CISCO = lib.mkForce (option no);
      NET_VENDOR_CORTINA = lib.mkForce (option no);
      NET_VENDOR_DAVICOM = lib.mkForce (option no);
      NET_VENDOR_DEC = lib.mkForce (option no);
      NET_VENDOR_DLINK = lib.mkForce (option no);
      NET_VENDOR_EMULEX = lib.mkForce (option no);
      NET_VENDOR_ENGLEDER = lib.mkForce (option no);
      NET_VENDOR_EZCHIP = lib.mkForce (option no);
      NET_VENDOR_FUNGIBLE = lib.mkForce (option no);
      NET_VENDOR_GOOGLE = lib.mkForce (option no);
      NET_VENDOR_HISILICON = lib.mkForce (option no);
      NET_VENDOR_HUAWEI = lib.mkForce (option no);
      NET_VENDOR_I825XX = lib.mkForce (option no);
      NET_VENDOR_LITEX = lib.mkForce (option no);
      NET_VENDOR_MELLANOX = lib.mkForce (option no);
      NET_VENDOR_META = lib.mkForce (option no);
      NET_VENDOR_MICREL = lib.mkForce (option no);
      NET_VENDOR_MICROCHIP = lib.mkForce (option no);
      NET_VENDOR_MICROSEMI = lib.mkForce (option no);
      NET_VENDOR_MUCSE = lib.mkForce (option no);
      NET_VENDOR_MYRI = lib.mkForce (option no);
      NET_VENDOR_NATSEMI = lib.mkForce (option no);
      NET_VENDOR_NEBULA_MATRIX = lib.mkForce (option no);
      NET_VENDOR_NETRONOME = lib.mkForce (option no);
      NET_VENDOR_NI = lib.mkForce (option no);
      NET_VENDOR_NVIDIA = lib.mkForce (option no);
      NET_VENDOR_OKI = lib.mkForce (option no);
      NET_VENDOR_PENSANDO = lib.mkForce (option no);
      NET_VENDOR_QLOGIC = lib.mkForce (option no);
      NET_VENDOR_RDC = lib.mkForce (option no);
      NET_VENDOR_RENESAS = lib.mkForce (option no);
      NET_VENDOR_ROCKER = lib.mkForce (option no);
      NET_VENDOR_SAMSUNG = lib.mkForce (option no);
      NET_VENDOR_SEEQ = lib.mkForce (option no);
      NET_VENDOR_SILAN = lib.mkForce (option no);
      NET_VENDOR_SIS = lib.mkForce (option no);
      NET_VENDOR_SMSC = lib.mkForce (option no);
      NET_VENDOR_SOCIONEXT = lib.mkForce (option no);
      NET_VENDOR_SOLARFLARE = lib.mkForce (option no);
      NET_VENDOR_STMICRO = lib.mkForce (option no);
      NET_VENDOR_SUN = lib.mkForce (option no);
      NET_VENDOR_SYNOPSYS = lib.mkForce (option no);
      NET_VENDOR_TEHUTI = lib.mkForce (option no);
      NET_VENDOR_TI = lib.mkForce (option no);
      NET_VENDOR_VERTEXCOM = lib.mkForce (option no);
      NET_VENDOR_VIA = lib.mkForce (option no);
      NET_VENDOR_WANGXUN = lib.mkForce (option no);
      NET_VENDOR_WIZNET = lib.mkForce (option no);
      NET_VENDOR_XILINX = lib.mkForce (option no);
      NET_VENDOR_ZTE = lib.mkForce (option no);
      DINGHAI = lib.mkForce (option no);
    };

    extraMeta = {
      description = "Ringo dedicated Linux 7.4 kernel v3 (Win11 x86-64-v3, math-optimized pure Rust BORE-RS + continuous BORE-GPU + Intel iGPU i915/xe/HWP Pareto TDP + Radeon RX 7000+ + GeForce RTX 3000+ Nova Rust)";
      branch = "7.4";
      platforms = [ "x86_64-linux" ];
    };
  }
)
