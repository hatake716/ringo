# modules/performance.nix — メモリ・ストレージ・CPU・GPU のパフォーマンス調整。

{ config, lib, pkgs, ringoInstall, ... }:

let
  sp = config.ringo.spMode;
  hiMem = sp.features.highMemoryTuning;
  hiCfg = sp.settings.highMemoryTuning;
  gpuOn = sp.features.amdDualGpu;
  gpuCfg = sp.settings.amdDualGpu;
  gpuVendor = if gpuOn then gpuCfg.gpuVendor else "auto";
  isAmd = gpuOn && gpuVendor == "amd";
  isDualAmd = isAmd && gpuCfg.dualGpuEnable && gpuCfg.displayGpuPci != "" && gpuCfg.computeGpuPci != "";
  usePpd = (!gpuOn) || gpuCfg.powerProfilesDaemonEnable;
  tmpUseZram = if hiMem then hiCfg.tmpUseZram else false;

  # GameMode・Strata・仮想化・起動時初期化が呼び出す固定引数専用の電力/GPUプロファイル切替ヘルパー。
  # AMD / Intel / NVIDIA のいずれでも安全に動作し、VFIO パススルー中や未バインドの GPU には触れない。
  gpuPerfMode = pkgs.writeShellApplication {
    name = "gpu-perf-mode";
    runtimeInputs = [ pkgs.coreutils ];
    text = ''
      mode="''${1:-}"
      gpu_vendor="${gpuVendor}"
      compute_pci="${if gpuCfg.dualGpuEnable then gpuCfg.computeGpuPci else gpuCfg.displayGpuPci}"
      compute_dev="/sys/bus/pci/devices/''${compute_pci}"

      set_cpu_mode() {
        local gov="$1"
        local epp="$2"
        local f
        for f in /sys/devices/system/cpu/cpu*/cpufreq/scaling_governor; do
          [ -w "$f" ] || continue
          printf '%s\n' "$gov" > "$f" 2>/dev/null || true
        done
        for f in /sys/devices/system/cpu/cpu*/cpufreq/energy_performance_preference; do
          [ -w "$f" ] || continue
          printf '%s\n' "$epp" > "$f" 2>/dev/null || true
        done
      }

      set_amd_gpu() {
        local level="$1"
        local profile="$2"
        local drv
        [ -n "$compute_pci" ] || return 0
        [ -L "$compute_dev/driver" ] || return 0
        drv="$(basename "$(readlink -f "$compute_dev/driver")")"
        [ "$drv" = "amdgpu" ] || return 0
        if [ -w "$compute_dev/power_dpm_force_performance_level" ]; then
          printf 'manual\n' > "$compute_dev/power_dpm_force_performance_level" 2>/dev/null || true
        fi
        if [ -w "$compute_dev/pp_power_profile_mode" ]; then
          printf '%s\n' "$profile" > "$compute_dev/pp_power_profile_mode" 2>/dev/null || true
        fi
        if [ -w "$compute_dev/power_dpm_force_performance_level" ]; then
          printf '%s\n' "$level" > "$compute_dev/power_dpm_force_performance_level" 2>/dev/null || true
        fi
      }

      set_intel_gpu() {
        local boost="$1"
        local card max_f min_f
        for card in /sys/class/drm/card[0-9]*; do
          [ -r "$card/gt_RP0_freq_mhz" ] && [ -w "$card/gt_boost_freq_mhz" ] || continue
          max_f="$(cat "$card/gt_RP0_freq_mhz" 2>/dev/null || true)"
          min_f="$(cat "$card/gt_RPn_freq_mhz" 2>/dev/null || true)"
          if [ "$boost" = "high" ] && [ -n "$max_f" ]; then
            printf '%s\n' "$max_f" > "$card/gt_boost_freq_mhz" 2>/dev/null || true
          elif [ "$boost" = "auto" ] && [ -n "$min_f" ] && [ -n "$max_f" ]; then
            printf '%s\n' "$max_f" > "$card/gt_boost_freq_mhz" 2>/dev/null || true
          fi
        done
      }

      set_nvidia_gpu() {
        local boost="$1"
        local smi="/run/current-system/sw/bin/nvidia-smi"
        [ -x "$smi" ] || return 0
        if [ "$boost" = "high" ]; then
          "$smi" -pm 1 >/dev/null 2>&1 || true
        fi
      }

      apply_gpu_profile() {
        local level="$1"
        local amd_profile="$2"
        case "$gpu_vendor" in
          amd) set_amd_gpu "$level" "$amd_profile" ;;
          intel) set_intel_gpu "$level" ;;
          nvidia) set_nvidia_gpu "$level" ;;
          *) set_amd_gpu "$level" "$amd_profile"; set_intel_gpu "$level" ;;
        esac
      }

      case "$mode" in
        game)
          set_cpu_mode performance performance
          apply_gpu_profile high 1
          ;;
        game-end-compute)
          set_cpu_mode powersave balance_performance
          apply_gpu_profile high 5
          ;;
        game-end-idle)
          set_cpu_mode powersave balance_performance
          apply_gpu_profile auto 5
          ;;
        compute)
          apply_gpu_profile high 5
          ;;
        idle)
          set_cpu_mode powersave balance_performance
          apply_gpu_profile auto 5
          ;;
        *)
          echo "usage: gpu-perf-mode {game|game-end-compute|game-end-idle|compute|idle}" >&2
          exit 2
          ;;
      esac
    '';
  };
in
lib.mkMerge [
  {
    ## ---- メモリ (全端末共通 + SP highMemoryTuning 分岐) ---------------------

    # 8 GB 既定では物理 RAM の 100% を zstd 圧縮スワップとして割り当て実質容量を拡大。
    # SP 高メモリモードでは設定値 (既定 30%) を使用する。
    zramSwap = {
      enable = true;
      algorithm = "zstd";
      memoryPercent = if hiMem then hiCfg.zramMemoryPercent else 100;
      priority = 100;
    };

    # 8 GB 既定では /tmp をディスク上に置いて RAM 消費を回避し、起動時に掃除する。
    boot.tmp.useZram = tmpUseZram;
    boot.tmp.cleanOnBoot = lib.mkIf (!tmpUseZram) true;

    # ユーザー空間 OOM 防御: cgroup メモリ圧力を systemd-oomd で監視しつつ、
    # 緊急時の最終防衛線として earlyoom を併用する。
    systemd.oomd = {
      enable = true;
      enableRootSlice = true;
      enableUserSlices = true;
      settings.OOM = {
        DefaultMemoryPressureLimit = "60%";
        DefaultMemoryPressureDurationSec = "20s";
      };
    };
    # session.slice (コンポジタ・PipeWire・dbus-broker) は app.slice より優先保護する。
    systemd.user.units."session.slice" = {
      overrideStrategy = "asDropin";
      text = ''
        [Slice]
        ManagedOOMMemoryPressure=auto
      '';
    };

    services.earlyoom = {
      enable = true;
      freeMemThreshold = if hiMem then 4 else 5;
      freeMemKillThreshold = if hiMem then 2 else 3;
      freeSwapThreshold = 10;
      freeSwapKillThreshold = 5;
      extraArgs = [
        "--prefer" "^(chrome|chromium|brave|firefox|Web Content|electron|antigravity|code|rustc|cc1plus|ld\\.lld|java)$"
        "--avoid" "^(ringo-shell|ringo-shell-ui|systemd|systemd-journald|dbus-broker|sshd|strata-runtime|strata-server)$"
      ];
    };

    boot.kernel.sysctl = {
      "vm.dirty_background_bytes" = if hiMem then 67108864 else 33554432;
      "vm.dirty_bytes" = if hiMem then 268435456 else 134217728;
      "vm.swappiness" = if hiMem then hiCfg.swappiness else 150;
      "vm.vfs_cache_pressure" = if hiMem then hiCfg.vfsCachePressure else 100;
      "vm.page-cluster" = 0;
      "vm.stat_interval" = 10;
      "kernel.nmi_watchdog" = 0;
      "vm.watermark_scale_factor" = if hiMem then hiCfg.watermarkScaleFactor else 20;
      "vm.min_free_kbytes" = if hiMem then hiCfg.minFreeKbytes else 65536;
      "vm.compaction_proactiveness" = 20;
      "vm.max_map_count" = lib.mkIf (hiMem || sp.features.steamGaming) 2147483642;
      "kernel.sched_autogroup_enabled" = lib.mkIf (hiMem || sp.features.strataAi) 0;
    };

    services.ananicy = lib.mkIf (hiMem && hiCfg.ananicyEnable) {
      enable = true;
      package = pkgs.ananicy-cpp;
      rulesProvider = pkgs.ananicy-rules-cachyos;
      extraRules = [
        { name = "ringo-shell"; type = "LowLatency_RT"; }
        { name = "strata-runtime"; nice = 5; }
        { name = "strata-server"; nice = 5; }
      ];
    };

    ## ---- ストレージ ---------------------------------------------------------

    fileSystems."/".options = [ "noatime" ];

    # NVMe ドライブへ純 Rust BORE-IO (5 ドメイン + lzcnt p99 制御) を自動適用。
    services.udev.extraRules = ''
      ACTION=="add|change", KERNEL=="nvme[0-9]n[0-9]", ATTR{queue/scheduler}="bore-io"
    '';

    environment.sessionVariables.MESA_SHADER_CACHE_MAX_SIZE =
      if gpuOn then gpuCfg.mesaShaderCacheMaxSize else "2G";

    ## ---- メモリロック (GPU pinned memory) -----------------------------------

    systemd.settings.Manager.DefaultLimitMEMLOCK =
      lib.mkIf (hiMem && hiCfg.unlimitedMemlock) "infinity";
  }

  # SP GPU 最適化オンかつ固定ガバナー選択時: gpu-perf-mode と起動時プロファイルを使用。
  (lib.mkIf (!usePpd) {
    powerManagement.cpuFreqGovernor = "powersave";
    services.power-profiles-daemon.enable = false;

    environment.systemPackages = [ gpuPerfMode ];

    security.sudo.extraRules = lib.mkAfter [{
      users = [ ringoInstall.userName ];
      runAs = "root";
      commands = map (arg: {
        command = "/run/current-system/sw/bin/gpu-perf-mode ${arg}";
        options = [ "NOPASSWD" ];
      }) [ "game" "game-end-compute" "game-end-idle" "compute" "idle" ];
    }];

    systemd.services.cpu-epp-default = {
      description = "Apply default balanced CPU EPP and idle GPU profile";
      wantedBy = [ "multi-user.target" ];
      after = [ "cpufreq.service" ];
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
        ExecStart = "${gpuPerfMode}/bin/gpu-perf-mode idle";
      };
    };
  })

  # AMD デュアル GPU 構成時の udev 電力プロファイル規則。
  (lib.mkIf isDualAmd {
    services.udev.extraRules = ''
      # 表示担当 GPU: 高リフレッシュレートでのフリッカー防止とコンポジタ応答性のため high + WINDOW_3D (index 7)
      SUBSYSTEM=="pci", DRIVER=="amdgpu", KERNEL=="${gpuCfg.displayGpuPci}", ATTR{power_dpm_force_performance_level}="high", ATTR{pp_power_profile_mode}="7"
      # 計算・ゲーム・パススルー担当 GPU: 起動時は auto + COMPUTE (index 5) で待機電力を削減
      SUBSYSTEM=="pci", DRIVER=="amdgpu", KERNEL=="${gpuCfg.computeGpuPci}", ATTR{power_dpm_force_performance_level}="auto", ATTR{pp_power_profile_mode}="5"
      # PCI ランタイムサスペンドを無効化 (カーネル引数 amdgpu.runpm=0 と併用)
      SUBSYSTEM=="pci", DRIVER=="amdgpu", ATTR{power/control}="on"
    '';
  })

  (lib.mkIf usePpd {
    services.power-profiles-daemon.enable = lib.mkDefault true;
    # power-profiles-daemon 併用時でも GameMode / VM 連動から安全に呼べるようヘルパーのみ配置。
    environment.systemPackages = lib.mkIf gpuOn [ gpuPerfMode ];
  })
]
