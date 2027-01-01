# Ringo 専用 Linux 7.4 カーネル v4-gpucc (`linux-ringo`, `7.4.0-ringo4-gpucc`)
#
# - ベース: Linux 7.4 (公式 mainline tarball)
# - 特化目的: ゲームプレイ・デスクトップアプリケーションの低レイテンシ応答性・高速起動・省電力化
# - 純 C & gpucc 一括ビルド対応: Ringo v4 の 7 サブシステムを純 C へ統一し、
#   `CONFIG_RUST=n` かつ上流 Rust ドライバを無効化。GCC / `gpucc` 双方で
#   built-in C + loadable `.ko` + `*.mod.c` + `v4l2loopback` までビルド可能。
# - CPU 要件: Windows 11 対応 Intel (第 8 世代以降) / AMD (Zen+/Zen 2 以降) の
#   x86-64-v3 ISA ベースラインに限定し、ARM/SoC/DT 等の非 x86 要素とレガシー周辺機器を徹底排除
# - 起動高速化: LZ4 カーネル圧縮・並列ページ初期化 (`DEFERRED_STRUCT_PAGE_INIT`)・
#   ルート必須ドライバ built-in 化・GPU 非同期並列プローブ・重量デバッグ機構撤去・幽霊 UART 排除
# - スケジューラ: BORE 7.2 数学最適化を純 C コア + FFI として vmlinux へ直接組み込み
#   (`kernel/sched/bore_ffi.c` + `kernel/sched/bore_c.c` + `bore_core.h`)
# - GPU サブシステム (Ringo GPU-C v4):
#   - 純 C インカーネル実装 (`drivers/gpu/ringo_gpu_ffi.c` + `drivers/gpu/ringo_gpu_c.c`)
#     による 3 社世代アービタ・バックエンド調停・32bit `IP_VERSION` 修正・非同期プローブ・連続 Lipschitz BORE-GPU Fair
#   - AMD Radeon RX 7000 番台以降 (RDNA3 / GFX11・RDNA4 / GFX12+、レガシー DCE/GCN/Radeon 排除)
#   - NVIDIA GeForce RTX 3000 番台以降 (`nouveau` + プロプライエタリ KMS 安全バックエンド調停、`nova-core` は無効化)
#   - Intel Arc 全機種 (`xe` 統一＋UMA/GuC 最適化) および Win11 世代 Intel 内蔵 GPU
#     Gen9.5–12 (`i915` 優先度/RPS/LLC Ring/busywait/waitboost 最適化)
# - 省電力/低遅延: POWER-C v4 (`.reflect` 学習 + ブレークイーブン C-state + `NO_HZ_IDLE` tickless 復活)、
#   NTSYNC-C v4 (Ski-Rental 適応スピン)、NET-C v4 (16-slot フロー EWMA 分類)
{
  lib,
  fetchurl,
  buildLinux,
  runCommand,
  python3,
  llvmPackages ? null,
  lz4,
  fastDevBuild ? false,
  useGpucc ? false,
  gpucc ? null,
  ...
}@args:

assert !useGpucc || gpucc != null;

let
  kernelSource = builtins.fromJSON (builtins.readFile ./linux-ringo/source.json);
  version = kernelSource.version;
  srcVersion = kernelSource.srcVersion;
  branch = kernelSource.branch;
  majorSeries = lib.head (lib.splitString "." branch);
  localVersion = kernelSource.localVersion;
  modDirVersion = "${version}${localVersion}";

  src = fetchurl {
    urls = [
      "mirror://kernel/linux/kernel/v${majorSeries}.x/linux-${srcVersion}.tar.xz"
      kernelSource.url
    ];
    hash = kernelSource.hash;
  };

  # Ringo v4-gpucc 純 C カーネルコンポーネント群 (BORE / GPU / NTSYNC /
  # ZRAM / POWER / BORE-IO / NET) のソース計 29 ファイルを、
  # configfile / kernel / build-gpucc のすべてへ同一内容で注入する決定的パッチとして生成する。
  ringoCFilesPatch = runCommand "ringo-c-files.patch" {
    nativeBuildInputs = [ python3 ];
  } ''
    python3 - <<'PY' > "$out"
    from pathlib import Path

    files = [
        ("include/linux/ringo_core_types.h", "${./linux-ringo/c/ringo_core_types.h}"),
        ("include/linux/sched/bore.h", "${./linux-ringo/c/bore.h}"),
        ("kernel/sched/bore_core.h", "${./linux-ringo/c/bore_core.h}"),
        ("kernel/sched/bore_ffi.c", "${./linux-ringo/c/bore_ffi.c}"),
        ("kernel/sched/bore_c.c", "${./linux-ringo/c/bore_c.c}"),
        ("include/linux/ringo_gpu.h", "${./linux-ringo/c/ringo_gpu.h}"),
        ("drivers/gpu/ringo_gpu_core.h", "${./linux-ringo/c/ringo_gpu_core.h}"),
        ("drivers/gpu/ringo_gpu_ffi.c", "${./linux-ringo/c/ringo_gpu_ffi.c}"),
        ("drivers/gpu/ringo_gpu_c.c", "${./linux-ringo/c/ringo_gpu_c.c}"),
        ("include/linux/ringo_ntsync.h", "${./linux-ringo/c/ringo_ntsync.h}"),
        ("drivers/misc/ringo_ntsync_core.h", "${./linux-ringo/c/ringo_ntsync_core.h}"),
        ("drivers/misc/ntsync_ringo_ffi.c", "${./linux-ringo/c/ntsync_ringo_ffi.c}"),
        ("drivers/misc/ntsync_c.c", "${./linux-ringo/c/ntsync_c.c}"),
        ("include/linux/ringo_zram.h", "${./linux-ringo/c/ringo_zram.h}"),
        ("drivers/block/ringo_zram_core.h", "${./linux-ringo/c/ringo_zram_core.h}"),
        ("drivers/block/ringo_zram_ffi.c", "${./linux-ringo/c/ringo_zram_ffi.c}"),
        ("drivers/block/ringo_zram_c.c", "${./linux-ringo/c/ringo_zram_c.c}"),
        ("include/linux/ringo_power.h", "${./linux-ringo/c/ringo_power.h}"),
        ("drivers/cpuidle/governors/ringo_power_core.h", "${./linux-ringo/c/ringo_power_core.h}"),
        ("drivers/cpuidle/governors/ringo_power_ffi.c", "${./linux-ringo/c/ringo_power_ffi.c}"),
        ("drivers/cpuidle/governors/ringo_power_c.c", "${./linux-ringo/c/ringo_power_c.c}"),
        ("include/linux/ringo_io.h", "${./linux-ringo/c/ringo_io.h}"),
        ("block/ringo_io_core.h", "${./linux-ringo/c/ringo_io_core.h}"),
        ("block/bore_io_ffi.c", "${./linux-ringo/c/bore_io_ffi.c}"),
        ("block/bore_io_c.c", "${./linux-ringo/c/bore_io_c.c}"),
        ("include/linux/ringo_net.h", "${./linux-ringo/c/ringo_net.h}"),
        ("net/sched/ringo_net_core.h", "${./linux-ringo/c/ringo_net_core.h}"),
        ("net/sched/ringo_net_ffi.c", "${./linux-ringo/c/ringo_net_ffi.c}"),
        ("net/sched/ringo_net_c.c", "${./linux-ringo/c/ringo_net_c.c}"),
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
(buildLinux (
  (removeAttrs args [
    "runCommand"
    "python3"
    "fetchurl"
    "buildLinux"
    "llvmPackages"
    "lz4"
    "fastDevBuild"
    "useGpucc"
    "gpucc"
  ])
  // {
    pname = "linux-ringo";
    inherit version modDirVersion src;
    enableCommonConfig = true;
    ignoreConfigErrors = false;

    kernelPatches = [
      {
        name = "ringo-c-files";
        patch = ringoCFilesPatch;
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
      {
        name = "ringo-fast-module-ftrace-and-btrtl-fix";
        patch = ./linux-ringo/patches/0010-ringo-fast-module-ftrace-and-btrtl-fix.patch;
      }
    ];

    structuredExtraConfig = with lib.kernel; {
      ## ---- カーネル識別子 ---------------------------------------------------
      LOCALVERSION = lib.mkForce (freeform localVersion);
      LOCALVERSION_AUTO = lib.mkForce no;

      ## ---- 純 C & gpucc-native コンパイルプロファイル ---------------------
      LTO_NONE = lib.mkForce yes;
      LTO_CLANG_THIN = lib.mkForce (option no);
      RUST_INLINE_HELPERS = lib.mkForce (option no);
      GCC_PLUGINS = lib.mkForce (option no);

      ## ---- Rust 無効化・上流 Rust ドライバ廃止・純 C Binder 維持 -----------
      RUST = lib.mkForce (option no);
      BLK_DEV_RUST_NULL = lib.mkForce (option no);
      DRM_PANIC_SCREEN_QR_CODE = lib.mkForce (option no);
      ANDROID_BINDER_IPC_RUST = lib.mkForce (option no);
      ANDROID_BINDER_DEVICES = lib.mkForce (option no);

      ## ---- gpucc ネイティブビルド互換プロファイル (GCC & gpucc 共通) --------
      # rasdaemon (tracefs) と ananicy-cpp (tp/sched/sched_process_{exec,fork},
      # CO-RE/BTF 不要) のため最小限のトレース基盤 (FTRACE/TRACING/EVENT_TRACING/
      # TRACEPOINTS/KPROBE_EVENTS/BPF_EVENTS) のみ有効化し、-pg/mcount 系
      # (FUNCTION_TRACER / DYNAMIC_FTRACE 等) は無効のまま維持する。
      MITIGATION_RETPOLINE = lib.mkForce no;
      MITIGATION_SLS = lib.mkForce (option no);
      MITIGATION_SRSO = lib.mkForce (option no);
      MITIGATION_RETHUNK = lib.mkForce (option no);
      MITIGATION_CALL_DEPTH_TRACKING = lib.mkForce (option no);
      MITIGATION_ITS = lib.mkForce (option no);
      MITIGATION_UNRET_ENTRY = lib.mkForce (option no);
      X86_KERNEL_IBT = lib.mkForce (option no);
      STACKPROTECTOR = lib.mkForce no;
      STACKPROTECTOR_STRONG = lib.mkForce (option no);
      RANDOMIZE_KSTACK_OFFSET = lib.mkForce no;
      RANDOMIZE_KSTACK_OFFSET_DEFAULT = lib.mkForce (option no);
      FTRACE = lib.mkForce yes;
      TRACEPOINTS = lib.mkForce yes;
      TRACING = lib.mkForce yes;
      EVENT_TRACING = lib.mkForce yes;
      FUNCTION_TRACER = lib.mkForce (option no);
      DYNAMIC_FTRACE = lib.mkForce (option no);
      FUNCTION_GRAPH_TRACER = lib.mkForce (option no);
      FUNCTION_GRAPH_RETVAL = lib.mkForce (option no);
      RING_BUFFER_BENCHMARK = lib.mkForce (option no);
      FTRACE_SYSCALLS = lib.mkForce (option no);
      STACK_TRACER = lib.mkForce (option no);
      SCHED_TRACER = lib.mkForce (option no);
      BPF_EVENTS = lib.mkForce yes;
      BPF_LSM = lib.mkForce (option no);
      HID_BPF = lib.mkForce (option no);
      KPROBE_EVENTS = lib.mkForce yes;
      UPROBE_EVENTS = lib.mkForce (option no);
      BLK_DEV_IO_TRACE = lib.mkForce (option no);
      NET_DROP_MONITOR = lib.mkForce (option no);
      IWLWIFI_DEVICE_TRACING = lib.mkForce (option no);
      TRACE_REMOTE = lib.mkForce (option no);
      TRACE_REMOTE_TEST = lib.mkForce (option no);
      SIMPLE_RING_BUFFER = lib.mkForce (option no);
      PREEMPTIRQ_DELAY_TEST = lib.mkForce (option no);
      KPROBE_EVENT_GEN_TEST = lib.mkForce (option no);
      STM_SOURCE_FTRACE = lib.mkForce (option no);
      DEBUG_ENTRY = lib.mkForce no;
      UNWINDER_ORC = lib.mkForce no;
      UNWINDER_FRAME_POINTER = lib.mkForce yes;

      ## ---- 純 C BORE-C スケジューラ & Ringo GPU-C / 各種 C サブシステム -----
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

      # NVIDIA GeForce RTX 3000 番台以降 (`nouveau` + プロプライエタリ KMS 安全バックエンド調停; Rust Nova 無効化)
      NOVA_CORE = lib.mkForce (option no);
      DRM_NOVA = lib.mkForce (option no);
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

      ## ---- v4: 非 x86 (ARM / RISC-V / PowerPC / SoC / DeviceTree) 完全排除 -
      OF = lib.mkForce no;
      OF_OVERLAY = lib.mkForce (option no);

      # ARM / モバイル MIPI ディスプレイ・非 PC DRM ブリッジ排除
      # (DRM_PANEL / DRM_MIPI_DSI コアは i915 / xe が select するため維持)
      DRM_MIPI_DBI = lib.mkForce (option no);
      DRM_KOMEDA = lib.mkForce (option no);
      DRM_ETNAVIV = lib.mkForce (option no);
      DRM_ARCPGU = lib.mkForce (option no);
      DRM_HISI_HIBMC = lib.mkForce (option no);
      DRM_LOGICVC = lib.mkForce (option no);
      DRM_GM12U320 = lib.mkForce (option no);
      DRM_GUD = lib.mkForce (option no);
      DRM_APPLETBDRM = lib.mkForce (option no);
      DRM_CIRRUS_QEMU = lib.mkForce (option no);
      DRM_MGAG200 = lib.mkForce (option no);
      DRM_AST = lib.mkForce (option no);
      DRM_I2C_ADV7511 = lib.mkForce (option no);
      DRM_I2C_NXP_TDA998X = lib.mkForce (option no);
      DRM_ANALOGIX_ANX6345 = lib.mkForce (option no);
      DRM_ANALOGIX_ANX7625 = lib.mkForce (option no);
      DRM_ANALOGIX_ANX78XX = lib.mkForce (option no);
      DRM_CDNS_DSI = lib.mkForce (option no);
      DRM_CDNS_MHDP8546 = lib.mkForce (option no);
      DRM_CHIPONE_ICN6211 = lib.mkForce (option no);
      DRM_CHRONTEL_CH7033 = lib.mkForce (option no);
      DRM_ITE_IT6263 = lib.mkForce (option no);
      DRM_ITE_IT6505 = lib.mkForce (option no);
      DRM_ITE_IT66121 = lib.mkForce (option no);
      DRM_LONTIUM_LT8713SX = lib.mkForce (option no);
      DRM_LONTIUM_LT8912B = lib.mkForce (option no);
      DRM_LONTIUM_LT9211 = lib.mkForce (option no);
      DRM_LONTIUM_LT9611 = lib.mkForce (option no);
      DRM_LONTIUM_LT9611UXC = lib.mkForce (option no);
      DRM_LVDS_CODEC = lib.mkForce (option no);
      DRM_MEGACHIPS_STDPXXXX_GE_B850V3_FW = lib.mkForce (option no);

      # ARM / スマホ CSI-2 カメラセンサー・レンズ排除 (USB UVC カメラは維持)
      VIDEO_CAMERA_SENSOR = lib.mkForce (option no);
      VIDEO_CAMERA_LENS = lib.mkForce (option no);
      V4L2_FLASH_LED_CLASS = lib.mkForce (option no);

      # PC 標準 CMOS RTC を built-in 維持 (RTC_I2C_AND_SPI は非 prompt 既定値 y if I2C=y のため触らない)
      RTC_DRV_CMOS = lib.mkForce yes;

      # ARM / SoC 向けサブシステム・バス・FPGA・1-Wire・DSA スイッチ排除
      SPMI = lib.mkForce no;
      SLIMBUS = lib.mkForce no;
      INTERCONNECT = lib.mkForce no;
      REMOTEPROC = lib.mkForce no;
      RPMSG_CHAR = lib.mkForce (option no);
      RPMSG_CTRL = lib.mkForce (option no);
      RPMSG_NS = lib.mkForce (option no);
      RPMSG_MTK_SCP = lib.mkForce (option no);
      RPMSG_QCOM_GLINK_RPM = lib.mkForce (option no);
      RPMSG_QCOM_GLINK_SMEM = lib.mkForce (option no);
      RPMSG_QCOM_SMD = lib.mkForce (option no);
      RPMSG_VIRTIO = lib.mkForce (option no);
      FPGA = lib.mkForce no;
      HSI = lib.mkForce no;
      GNSS = lib.mkForce no;
      W1 = lib.mkForce no;
      BATTERY_DS2780 = lib.mkForce (option no);
      BATTERY_DS2781 = lib.mkForce (option no);
      MOST = lib.mkForce no;
      GREYBUS = lib.mkForce no;
      COUNTER = lib.mkForce no;
      NET_DSA = lib.mkForce no;
      FSL_EDMA = lib.mkForce (option no);
      QCOM_EMAC = lib.mkForce (option no);
      QCOM_HIDMA = lib.mkForce (option no);
      QCOM_HIDMA_MGMT = lib.mkForce (option no);
      MTK_T7XX = lib.mkForce (option no);
      MEDIATEK_GE_PHY = lib.mkForce (option no);
      RENESAS_PHY = lib.mkForce (option no);
      ROCKCHIP_PHY = lib.mkForce (option no);

      # IBM PowerPC 専用 842 圧縮排除
      CRYPTO_842 = lib.mkForce (option no);
      "842_COMPRESS" = lib.mkForce (option no);
      "842_DECOMPRESS" = lib.mkForce (option no);
      ZRAM_BACKEND_842 = lib.mkForce (option no);

      # Pre-Win11 古い Intel SoC pinctrl 排除
      PINCTRL_BAYTRAIL = lib.mkForce (option no);
      PINCTRL_CHERRYVIEW = lib.mkForce (option no);
      PINCTRL_BROXTON = lib.mkForce (option no);
      PINCTRL_GEMINILAKE = lib.mkForce (option no);
      PINCTRL_DENVERTON = lib.mkForce (option no);
      PINCTRL_SUNRISEPOINT = lib.mkForce (option no);

      # ARM / 組込み向け SND_SOC プラットフォーム排除 (SOF / AMD / HDA / USB Audio は維持)
      SND_SOC_ADI = lib.mkForce (option no);
      SND_SOC_ATMEL_SSC = lib.mkForce (option no);
      SND_SOC_BCM2835 = lib.mkForce (option no);
      SND_SOC_FSL_ASRC = lib.mkForce (option no);
      SND_SOC_FSL_SAI = lib.mkForce (option no);
      SND_SOC_FSL_SSI = lib.mkForce (option no);
      SND_SOC_FSL_SPDIF = lib.mkForce (option no);
      SND_SOC_FSL_ESAI = lib.mkForce (option no);
      SND_SOC_FSL_MICFIL = lib.mkForce (option no);
      SND_SOC_FSL_EASRC = lib.mkForce (option no);
      SND_SOC_HISILICON = lib.mkForce (option no);
      SND_SOC_IMG = lib.mkForce (option no);
      SND_SOC_MEDIATEK = lib.mkForce (option no);
      SND_SOC_MESON = lib.mkForce (option no);
      SND_SOC_QCOM = lib.mkForce (option no);
      SND_SOC_ROCKCHIP = lib.mkForce (option no);
      SND_SOC_SAMSUNG = lib.mkForce (option no);
      SND_SOC_SUN4I_CODEC = lib.mkForce (option no);
      SND_SOC_SUN8I_CODEC = lib.mkForce (option no);
      SND_SOC_TEGRA = lib.mkForce (option no);
      SND_SOC_TI_EDMA_PCM = lib.mkForce (option no);
      SND_SOC_TI_SDMA_PCM = lib.mkForce (option no);
      SND_SOC_XILINX_I2S = lib.mkForce (option no);
      SND_SOC_XILINX_AUDIO_FORMATTER = lib.mkForce (option no);
      SND_SOC_XILINX_SPDIF = lib.mkForce (option no);

      ## ---- v4: 現代 PC レガシー周辺機器互換性のさらなる切断 ----------------
      # 旧 SCSI テープ・チェンジャー・旧 HBA / FC / iSCSI 排除 (CDROM/BLK_DEV_SR は ISO/VM 用に維持)
      CHR_DEV_ST = lib.mkForce no;
      CHR_DEV_OSST = lib.mkForce (option no);
      CHR_DEV_SCH = lib.mkForce no;
      SCSI_3W_9XXX = lib.mkForce (option no);
      SCSI_3W_SAS = lib.mkForce (option no);
      SCSI_ACARD = lib.mkForce (option no);
      SCSI_ADVANSYS = lib.mkForce (option no);
      SCSI_AIC7XXX = lib.mkForce (option no);
      AIC7XXX_DEBUG_ENABLE = lib.mkForce (option no);
      SCSI_AIC79XX = lib.mkForce (option no);
      AIC79XX_DEBUG_ENABLE = lib.mkForce (option no);
      SCSI_AIC94XX = lib.mkForce (option no);
      AIC94XX_DEBUG = lib.mkForce (option no);
      SCSI_AM53C974 = lib.mkForce (option no);
      SCSI_ARCMSR = lib.mkForce (option no);
      SCSI_BFA_FC = lib.mkForce (option no);
      SCSI_BNX2_ISCSI = lib.mkForce (option no);
      SCSI_BNX2X_FCOE = lib.mkForce (option no);
      SCSI_BUSLOGIC = lib.mkForce (option no);
      SCSI_DC395x = lib.mkForce (option no);
      SCSI_DMX3191D = lib.mkForce (option no);
      SCSI_ESAS2R = lib.mkForce (option no);
      SCSI_INITIO = lib.mkForce (option no);
      SCSI_INIA100 = lib.mkForce (option no);
      SCSI_IPR = lib.mkForce (option no);
      SCSI_ISCI = lib.mkForce (option no);
      SCSI_LPFC = lib.mkForce (option no);
      SCSI_MVSAS = lib.mkForce (option no);
      SCSI_MYLEX = lib.mkForce (option no);
      SCSI_PM8001 = lib.mkForce (option no);
      SCSI_QLA_FC = lib.mkForce (option no);
      SCSI_QLA_ISCSI = lib.mkForce (option no);
      SCSI_QLOGIC_1280 = lib.mkForce (option no);
      SCSI_SNIC = lib.mkForce (option no);
      SCSI_SYM53C8XX_2 = lib.mkForce (option no);
      SCSI_WD719X = lib.mkForce (option no);
      ATA_OVER_ETH = lib.mkForce (option no);
      SATA_SIL24 = lib.mkForce (option no);
      SATA_ACARD_AHCI = lib.mkForce (option no);

      # レガシー PC スピーカー・シリアル・旧入力・音声合成器排除
      PCSPKR_PLATFORM = lib.mkForce no;
      INPUT_PCSPKR = lib.mkForce (option no);
      SND_PCSP = lib.mkForce (option no);
      SND_MPU401 = lib.mkForce (option no);
      SND_MTPAV = lib.mkForce (option no);
      SND_SERIAL_U16550 = lib.mkForce (option no);
      SND_SERIAL_GENERIC = lib.mkForce (option no);
      SERIAL_8250_NR_UARTS = lib.mkForce (freeform "4");
      SERIAL_8250_RUNTIME_UARTS = lib.mkForce (freeform "0");
      SERIAL_8250_EXTENDED = lib.mkForce no;
      SERIAL_8250_MANY_PORTS = lib.mkForce (option no);
      SERIAL_8250_RSA = lib.mkForce (option no);
      SERIAL_8250_PCI = lib.mkForce (option no);
      SERIAL_8250_EXAR = lib.mkForce (option no);
      SERIAL_8250_MOXA_PCIE = lib.mkForce (option no);
      SERIAL_8250_MEN_MCB = lib.mkForce (option no);
      SERIAL_8250_PERICOM = lib.mkForce (option no);
      SERIAL_8250_NI = lib.mkForce (option no);
      SERIAL_8250_MID = lib.mkForce (option no);
      SERIAL_8250_DFL = lib.mkForce (option no);
      SERIAL_8250_KEBA = lib.mkForce (option no);
      SERIAL_8250_PCI1XXXX = lib.mkForce (option no);
      MOUSE_SERIAL = lib.mkForce (option no);
      MOUSE_VSXXXAA = lib.mkForce (option no);
      JOYSTICK_IFORCE_232 = lib.mkForce (option no);
      TABLET_SERIAL_WACOM4 = lib.mkForce (option no);
      SPEAKUP = lib.mkForce no;

      # レガシー USB カメラ (GSPCA)・非 PC HCD・特殊雑貨ドライバ排除
      USB_GSPCA = lib.mkForce no;
      USB_ISP116X_HCD = lib.mkForce (option no);
      USB_ISP1760 = lib.mkForce (option no);
      USB_OXU210HP_HCD = lib.mkForce (option no);
      USB_R8A66597_HCD = lib.mkForce (option no);
      USB_MAX3421_HCD = lib.mkForce (option no);
      USB_SL811_HCD = lib.mkForce (option no);
      USB_CHIPIDEA = lib.mkForce (option no);
      USB_FOT210_HCD = lib.mkForce (option no);
      USB_EHCI_FSL = lib.mkForce (option no);
      USB_EHCI_HCD_PLATFORM = lib.mkForce (option no);
      USB_OHCI_HCD_PLATFORM = lib.mkForce (option no);
      USB_ADUTUX = lib.mkForce (option no);
      USB_EMI26 = lib.mkForce (option no);
      USB_EMI62 = lib.mkForce (option no);
      USB_RIO500 = lib.mkForce (option no);
      USB_LEGOTOWER = lib.mkForce (option no);
      USB_LCD = lib.mkForce (option no);
      USB_LD = lib.mkForce (option no);
      USB_CYPRESS_CY7C63 = lib.mkForce (option no);
      USB_CYTHERM = lib.mkForce (option no);
      USB_IDMOUSE = lib.mkForce (option no);
      USB_FTDI_ELAN = lib.mkForce (option no);
      USB_APPLEDISPLAY = lib.mkForce (option no);
      USB_SISUSBVGA = lib.mkForce (option no);
      USB_TRANCEVIBRATOR = lib.mkForce (option no);
      USB_IOWARRIOR = lib.mkForce (option no);
      USB_ISIGHTFW = lib.mkForce (option no);
      USB_YUREX = lib.mkForce (option no);
      USB_EZUSB_FX2 = lib.mkForce (option no);
      USB_SERIAL_WHITEHEAT = lib.mkForce (option no);
      USB_SERIAL_KEYSPAN_PDA = lib.mkForce (option no);
      USB_SERIAL_KEYSPAN = lib.mkForce (option no);
      USB_CHAOSKEY = lib.mkForce (option no);
      USB_MDC800 = lib.mkForce (option no);
      USB_MICROTEK = lib.mkForce (option no);
      USB_ATM = lib.mkForce (option no);
      USB_USS720 = lib.mkForce (option no);
      USB_SEVSEG = lib.mkForce (option no);
      USB_LINK_LAYER_TEST = lib.mkForce (option no);

      # レガシー / 組込みネットワークプロトコル & サーバー専用機能排除
      CAN = lib.mkForce no;
      NFC = lib.mkForce no;
      "6LOWPAN" = lib.mkForce no;
      IEEE802154 = lib.mkForce no;
      BT_6LOWPAN = lib.mkForce (option no);
      X25 = lib.mkForce no;
      LAPB = lib.mkForce no;
      PHONET = lib.mkForce no;
      RDS = lib.mkForce no;
      TIPC = lib.mkForce no;
      MCTP = lib.mkForce no;
      BATMAN_ADV = lib.mkForce (option no);
      HSR = lib.mkForce no;
      DCB = lib.mkForce no;
      WAN = lib.mkForce no;
      SLIP = lib.mkForce (option no);
      SLIP_COMPRESSED = lib.mkForce (option no);
      SLIP_SMART = lib.mkForce (option no);
      PLIP = lib.mkForce (option no);
      EQUALIZER = lib.mkForce (option no);
      NET_SB1000 = lib.mkForce (option no);
      NET_FC = lib.mkForce (option no);
      IP_VS = lib.mkForce no;
      IP_VS_PROTO_TCP = lib.mkForce (option no);
      IP_VS_PROTO_UDP = lib.mkForce (option no);
      IP_VS_PROTO_ESP = lib.mkForce (option no);
      IP_VS_PROTO_AH = lib.mkForce (option no);
      IP_VS_IPV6 = lib.mkForce (option no);
      NVME_TARGET = lib.mkForce no;
      NVME_TARGET_PASSTHRU = lib.mkForce (option no);
      NVME_TARGET_AUTH = lib.mkForce (option no);
      NVME_TARGET_TCP_TLS = lib.mkForce (option no);
      NITRO_ENCLAVES = lib.mkForce (option no);
      ACRN_GUEST = lib.mkForce (option no);
      JAILHOUSE_GUEST = lib.mkForce (option no);
      VBOXGUEST = lib.mkForce (option no);
      VBOXSF_FS = lib.mkForce (option no);

      # レガシー / 非 PC ファイルシステム排除 (ext4/btrfs/xfs/f2fs/vfat/exfat/ntfs3/fuse/overlay/squashfs/cifs/nfs/9p/hfsplus は維持)
      ADFS_FS = lib.mkForce (option no);
      AFFS_FS = lib.mkForce (option no);
      BEFS_FS = lib.mkForce (option no);
      HPFS_FS = lib.mkForce (option no);
      OMFS_FS = lib.mkForce (option no);
      QNX4FS_FS = lib.mkForce (option no);
      QNX6FS_FS = lib.mkForce (option no);
      ORANGEFS_FS = lib.mkForce (option no);
      CODA_FS = lib.mkForce (option no);
      ZONEFS_FS = lib.mkForce (option no);
      MSDOS_FS = lib.mkForce (option no);
      EXT2_FS = lib.mkForce no;
      EXT2_FS_XATTR = lib.mkForce (option no);
      EXT2_FS_POSIX_ACL = lib.mkForce (option no);
      EXT2_FS_SECURITY = lib.mkForce (option no);
      NTFS_FS = lib.mkForce no;
      NTFS_FS_POSIX_ACL = lib.mkForce (option no);
      NTFS_FS_WOF_COMPRESSION = lib.mkForce (option no);

      ## ---- v4: 起動高速化・性能改善・省電力化 ------------------------------
      # 情報理論的ロード＋展開時間最小化: ZSTD より ~4x 高速な LZ4 bzImage 展開
      KERNEL_ZSTD = lib.mkForce no;
      KERNEL_LZ4 = lib.mkForce yes;
      RD_BZIP2 = lib.mkForce no;
      RD_LZMA = lib.mkForce no;
      RD_LZO = lib.mkForce no;

      # Amdahl 並列メモリ初期化 & ルート必須ドライバ built-in 化 (クリティカルパス短縮)
      DEFERRED_STRUCT_PAGE_INIT = lib.mkForce yes;
      NVME_CORE = lib.mkForce yes;
      NVME_AUTH = lib.mkForce yes;
      BLK_DEV_NVME = lib.mkForce yes;
      EXT4_FS = lib.mkForce yes;
      EXT4_USE_FOR_EXT2 = lib.mkForce yes;
      USB_XHCI_HCD = lib.mkForce yes;
      USB_XHCI_PCI = lib.mkForce yes;
      FAT_FS = lib.mkForce yes;
      VFAT_FS = lib.mkForce yes;
      NLS_CODEPAGE_437 = lib.mkForce yes;
      NLS_ISO8859_1 = lib.mkForce yes;

      # 常時デバッグ・プロファイリングオーバーヘッド除去
      MEM_ALLOC_PROFILING = lib.mkForce no;
      MEM_ALLOC_PROFILING_ENABLED_BY_DEFAULT = lib.mkForce (option no);
      PAGE_POISONING = lib.mkForce no;
      PM_DEBUG = lib.mkForce no;
      PM_ADVANCED_DEBUG = lib.mkForce (option no);
      PM_SLEEP_DEBUG = lib.mkForce (option no);
      PM_TRACE = lib.mkForce (option no);
      PM_TRACE_RTC = lib.mkForce (option no);
      DYNAMIC_DEBUG = lib.mkForce no;
      SCHEDSTATS = lib.mkForce no;
      FUNCTION_PROFILER = lib.mkForce (option no);
      PRINTK_INDEX = lib.mkForce no;
      SUNRPC_DEBUG = lib.mkForce (option no);
      CRASH_DUMP = lib.mkForce no;
      PROC_VMCORE = lib.mkForce (option no);
      KEXEC_HANDOVER = lib.mkForce (option no);
      KEXEC_HANDOVER_DEBUGFS = lib.mkForce (option no);
      DEBUG_MEMORY_INIT = lib.mkForce no;
      PNP_DEBUG_MESSAGES = lib.mkForce (option no);
      SCSI_MVSAS_DEBUG = lib.mkForce (option no);
      SCSI_IPR_TRACE = lib.mkForce (option no);
      SCSI_IPR_DUMP = lib.mkForce (option no);
      CIFS_DEBUG = lib.mkForce (option no);
      NETCONSOLE = lib.mkForce (option no);
      NETCONSOLE_DYNAMIC = lib.mkForce (option no);

      # 省電力デフォルト最適化 (VFIO/SP disablePcieAspm 時は cmdline pcie_aspm=off が優先)
      WQ_POWER_EFFICIENT_DEFAULT = lib.mkForce yes;
      PCIEASPM_DEFAULT = lib.mkForce (option no);
      PCIEASPM_POWERSAVE = lib.mkForce yes;
      SND_HDA_POWER_SAVE_DEFAULT = lib.mkForce (freeform "1");
    };

    extraMeta = {
      description = "Ringo dedicated Linux ${branch} kernel v4-gpucc (pure C 7 subsystems, Win11 x86-64-v3, non-x86/legacy pruned, LZ4+deferred-init fast boot, gpucc-native unmitigated/untraced profile)";
      inherit branch;
      platforms = [ "x86_64-linux" ];
    };
  }
)).overrideAttrs (old:
  {
    # Keep `gpucc` out of nativeBuildInputs: its freestanding `$out/include/{limits,stddef,stdint}.h`
    # would otherwise be added via `-isystem` to `NIX_CFLAGS_COMPILE` and shadow glibc for HOSTCC.
    nativeBuildInputs = (old.nativeBuildInputs or [ ]) ++ [ lz4 ] ++ lib.optionals useGpucc [ python3 ];
    passthru = (old.passthru or { }) // {
      inherit ringoCFilesPatch useGpucc;
    } // lib.optionalAttrs useGpucc {
      inherit gpucc;
    };
  }
  // lib.optionalAttrs useGpucc {
    requiredSystemFeatures = (old.requiredSystemFeatures or [ ]) ++ [ "rocm-gpu" ];

    buildPhase = ''
      runHook preBuild
      python3 ${./linux-ringo/build-gpucc.py} --nix-kbuild \
        --srctree "$PWD" \
        --objtree "$buildRoot" \
        --work-dir "$NIX_BUILD_TOP/gpucc-work" \
        --gpucc-dir "${gpucc}/bin" \
        --jobs "$NIX_BUILD_CORES" \
        -- "''${makeFlags[@]}"
      runHook postBuild
    '';

    preInstall = (old.preInstall or "") + ''
      real_cc=""
      new_make_flags=()
      for flag in "''${makeFlags[@]}"; do
        case "$flag" in
          CC=*) real_cc="''${flag#CC=}" ;;
          *) new_make_flags+=("$flag") ;;
        esac
      done
      if [ -n "$real_cc" ]; then
        export GPUCC_REAL_CC="$real_cc"
      else
        export GPUCC_REAL_CC="$(command -v gcc || command -v cc)"
      fi
      export GPUCC_NIX_MODE=1
      export GPUCC_EMPTY_STUB_O="$NIX_BUILD_TOP/gpucc-work/empty_stub.o"
      export GPUCC_MANIFEST_PATH="$NIX_BUILD_TOP/gpucc-work/install_manifest.jsonl"
      export GPUCC_CAPTURE_BASE="$buildRoot"
      export GPUCC_SRCTREE="$PWD"
      export GPUCC_LINK_MODE=1
      new_make_flags+=("CC=$NIX_BUILD_TOP/gpucc-work/capture_cc.sh")
      makeFlags=("''${new_make_flags[@]}")
    '';
  }
)
