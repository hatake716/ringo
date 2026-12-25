# Ringo 専用 Linux 7.4 カーネル (`linux-ringo`, `7.4.0-ringo`)
#
# - ベース: Linux 7.4 (公式 mainline tarball)
# - 特化目的: ゲームプレイ・デスクトップアプリケーションの低レイテンシ応答性
# - CPU 要件: Windows 11 対応 Intel (第 8 世代以降) / AMD (Zen+/Zen 2 以降) の
#   x86-64-v3 ISA ベースラインに限定し、それ以前のハードウェア互換性を排除
# - スケジューラ: BORE 7.1.0 を純 Rust で書き直したインカーネル実装
#   (`kernel/sched/bore_core.rs` + `kernel/sched/bore_rs.rs`) を `CONFIG_RUST=y`
#   で vmlinux へ直接組み込み (`kernel/sched/bore.c` は存在しない)
{
  lib,
  fetchurl,
  buildLinux,
  runCommand,
  python3,
  ...
}@args:

let
  version = "7.4.0";
  srcVersion = "7.4";
  localVersion = "-ringo";
  modDirVersion = "${version}${localVersion}";

  src = fetchurl {
    url = "mirror://kernel/linux/kernel/v7.x/linux-${srcVersion}.tar.xz";
    hash = "sha256-WeSkSScQEgwru7QwiiMBN9QOXDrd/aZW70QxU/AsXbY=";
  };

  # BORE-RS のソース 4 ファイルを、configfile / kernel の双方へ同一内容で注入する
  # 決定的 unified diff パッチとして生成する。
  boreRsFilesPatch = runCommand "ringo-bore-rs-files.patch" {
    nativeBuildInputs = [ python3 ];
  } ''
    python3 - <<'PY' > "$out"
    from pathlib import Path

    files = [
        ("include/linux/sched/bore.h", "${./linux-ringo/c/bore.h}"),
        ("kernel/sched/bore_ffi.c", "${./linux-ringo/c/bore_ffi.c}"),
        ("kernel/sched/bore_core.rs", "${./linux-ringo/src/core.rs}"),
        ("kernel/sched/bore_rs.rs", "${./linux-ringo/src/bore_rs.rs}"),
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
  ])
  // {
    pname = "linux-ringo";
    inherit version modDirVersion src;
    enableCommonConfig = true;
    ignoreConfigErrors = false;

    kernelPatches = [
      {
        name = "ringo-bore-rs-files";
        patch = boreRsFilesPatch;
      }
      {
        name = "ringo-win11-x86-64-v3-cpu";
        patch = ./linux-ringo/patches/0001-ringo-win11-x86-64-v3-cpu.patch;
      }
      {
        name = "ringo-bore-rs-hooks";
        patch = ./linux-ringo/patches/0002-ringo-bore-rs-hooks.patch;
      }
    ];

    structuredExtraConfig = with lib.kernel; {
      ## ---- カーネル識別子 ---------------------------------------------------
      LOCALVERSION = lib.mkForce (freeform localVersion);
      LOCALVERSION_AUTO = lib.mkForce no;

      ## ---- Rust サポート & BORE-RS スケジューラ ----------------------------
      RUST = lib.mkForce yes;
      SCHED_BORE = lib.mkForce yes;
      MIN_BASE_SLICE_NS = lib.mkForce (freeform "2000000");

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

      # 古い GPU / レガシー fbdev ドライバ排除 (simpledrm / FB_EFI は維持)
      DRM_RADEON = lib.mkForce no;
      DRM_GMA500 = lib.mkForce no;
      DRM_NOUVEAU_SVM = lib.mkForce (option yes);
      DRM_AMDGPU_SI = lib.mkForce no;
      DRM_AMDGPU_CIK = lib.mkForce no;
      DRM_AMD_DC_SI = lib.mkForce (option no);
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
    };

    extraMeta = {
      description = "Ringo dedicated Linux 7.4 kernel (Win11 x86-64-v3, gaming/latency tuned, pure Rust BORE-RS scheduler)";
      branch = "7.4";
      platforms = [ "x86_64-linux" ];
    };
  }
)
