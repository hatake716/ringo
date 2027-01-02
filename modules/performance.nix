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

  # OS レベルのカーネル MM 数学的チューニング（MGLRU 下限障壁・mTHP パレート粒度・
  # 条件付き KSM・NVMe Kyber レイテンシ目標設定）。
  ringoMmTune = pkgs.writeShellApplication {
    name = "ringo-mm-tune";
    runtimeInputs = [ pkgs.coreutils ];
    text = ''
      write_sysfs() {
        local path="$1" val="$2"
        if [ -w "$path" ]; then
          printf '%s\n' "$val" > "$path" 2>/dev/null || true
        fi
      }

      # 1. MGLRU ワーキングセット保護下限 (Denning の局所性原理)
      write_sysfs /sys/kernel/mm/lru_gen/min_ttl_ms "${if hiMem then "500" else "200"}"

      # 2. THP コンパクションストール防止 & mTHP パレート最適粒度 (32/64 KiB 中心)
      write_sysfs /sys/kernel/mm/transparent_hugepage/defrag "defer+madvise"
      write_sysfs /sys/kernel/mm/transparent_hugepage/hugepages-64kB/enabled "${if hiMem then "always" else "madvise"}"
      write_sysfs /sys/kernel/mm/transparent_hugepage/hugepages-32kB/enabled "madvise"
      write_sysfs /sys/kernel/mm/transparent_hugepage/hugepages-2048kB/enabled "madvise"

      # 3. 選択的・CPU 予算拘束型 KSM (仮想化有効時のみ稼働し、非 VM 用途のページ比較 CPU 消費を回避)
      if [ -d /sys/kernel/mm/ksm ]; then
        ${if sp.features.virtualisation then ''
        write_sysfs /sys/kernel/mm/ksm/smart_scan "1"
        write_sysfs /sys/kernel/mm/ksm/use_zero_pages "1"
        write_sysfs /sys/kernel/mm/ksm/advisor_mode "scan-time"
        write_sysfs /sys/kernel/mm/ksm/advisor_max_cpu "${if hiMem then "2" else "1"}"
        write_sysfs /sys/kernel/mm/ksm/run "1"
        '' else ''
        write_sysfs /sys/kernel/mm/ksm/run "0"
        ''}
      fi

      # 4. NVMe Kyber I/O スケジューラの読み取りレイテンシ目標 (1ms) を既存デバイスへ反映
      for p in /sys/block/nvme*/queue/iosched/read_lat_nsec; do
        write_sysfs "$p" "1000000"
      done
    '';
  };

  # zram-generator の disksize 設定前に多段 zstd 再圧縮アルゴリズムを登録する Pre-Setup ヘルパ。
  ringoZramPreSetup = pkgs.writeShellApplication {
    name = "ringo-zram-pre-setup";
    runtimeInputs = [ pkgs.coreutils pkgs.kmod ];
    text = ''
      dev="''${1:-zram0}"
      case "$dev" in
        zram[0-9]*) ;;
        *) exit 0 ;;
      esac

      zram_dir="/sys/block/$dev"
      if [ ! -d "$zram_dir" ]; then
        modprobe zram >/dev/null 2>&1 || true
      fi
      [ -d "$zram_dir" ] || exit 0

      disksize="$(tr -d '\0\n' < "$zram_dir/disksize" 2>/dev/null || printf '0')"
      if [ "$disksize" = "0" ]; then
        if [ -w "$zram_dir/recomp_algorithm" ]; then
          printf '%s\n' "algo=zstd priority=1" > "$zram_dir/recomp_algorithm" 2>/dev/null || true
          printf '%s\n' "algo=zstd priority=2" > "$zram_dir/recomp_algorithm" 2>/dev/null || true
        fi
        if [ -w "$zram_dir/algorithm_params" ]; then
          printf '%s\n' "priority=2 level=5" > "$zram_dir/algorithm_params" 2>/dev/null || true
        fi
      fi
    '';
  };

  # DFR 最適停止に基づく ZRAM 階層再圧縮・ゼロ解凍ライトバック・zsmalloc ヒステリシス整理。
  ringoZramMaintain = pkgs.writeShellApplication {
    name = "ringo-zram-maintain";
    runtimeInputs = [ pkgs.coreutils pkgs.gawk pkgs.gnugrep ];
    text = ''
      zram_dir="/sys/block/zram0"
      [ -d "$zram_dir" ] || exit 0

      write_sysfs() {
        local path="$1" val="$2"
        if [ -w "$path" ]; then
          printf '%s\n' "$val" > "$path" 2>/dev/null || true
        fi
      }

      # 性能非劣化ハードガード: avg10 >= limit_centi/100 なら 0 コストでスキップ
      psi_exceeds() {
        local file="$1" limit_centi="$2" val whole frac centi
        [ -r "$file" ] || return 1
        val="$(awk '/^some /{for(i=1;i<=NF;i++) if($i~/^avg10=/){sub(/^avg10=/,"",$i); print $i; exit}}' "$file" 2>/dev/null || true)"
        [ -n "$val" ] || return 1
        whole="''${val%%.*}"
        if [ "''${val#*.}" = "$val" ]; then
          frac="00"
        else
          frac="''${val#*.}"
          frac="''${frac:0:2}"
        fi
        while [ "''${#frac}" -lt 2 ]; do frac="''${frac}0"; done
        centi=$(( 10#''${whole:-0} * 100 + 10#''${frac:-0} ))
        [ "$centi" -ge "$limit_centi" ]
      }

      if psi_exceeds /proc/pressure/memory 50 || psi_exceeds /proc/pressure/cpu 1000; then
        exit 0
      fi

      # 安全動的検証付き階層再圧縮 (#1/#2 が [zstd] の場合のみ実行)
      if [ -r "$zram_dir/recomp_algorithm" ]; then
        recomp_info="$(tr -d '\0' < "$zram_dir/recomp_algorithm" 2>/dev/null || true)"
        if printf '%s\n' "$recomp_info" | grep -qE '^#1:.*\[zstd\]'; then
          write_sysfs "$zram_dir/idle" "${if hiMem then "300" else "180"}"
          write_sysfs "$zram_dir/recompress" "type=idle priority=1 max_pages=8192"
        fi
        if printf '%s\n' "$recomp_info" | grep -qE '^#2:.*\[zstd\]'; then
          write_sysfs "$zram_dir/idle" "${if hiMem then "1800" else "900"}"
          write_sysfs "$zram_dir/recompress" "type=idle priority=2 threshold=1024 max_pages=4096"
        fi
      fi


      # zsmalloc ヒステリシス・コンパクション (total >= 32 MiB かつ断片化率超過時のみ)
      if [ -r "$zram_dir/mm_stat" ]; then
        read -r _ compr total _ < "$zram_dir/mm_stat" || true
        if [ -n "''${compr:-}" ] && [ -n "''${total:-}" ] && [ "$total" -ge 33554432 ]; then
          frag_pct=${if hiMem then "12" else "10"}
          if [ $(( (total - compr) * 100 )) -gt $(( total * frag_pct )) ]; then
            write_sysfs "$zram_dir/compact" "1"
          fi
        fi
      fi
    '';
  };

  # GameMode・Strata・仮想化・起動時初期化が呼び出す固定引数専用の電力/GPUプロファイル切替ヘルパー。
  # AMD / Intel / NVIDIA のいずれでも安全に動作し、VFIO パススルー中や未バインドの GPU には触れない。
  gpuPerfMode = pkgs.writeShellApplication {
    name = "gpu-perf-mode";
    runtimeInputs = [ pkgs.coreutils ];
    text = ''
      mode="''${1:-}"
      gpu_vendor="${gpuVendor}"
      display_pci="${gpuCfg.displayGpuPci}"
      display_dev="/sys/bus/pci/devices/''${display_pci}"
      compute_pci="${if gpuCfg.dualGpuEnable then gpuCfg.computeGpuPci else ""}"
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

      set_amd_gpu_dev() {
        local pci="$1"
        local dev="$2"
        local level="$3"
        local profile="$4"
        local drv
        [ -n "$pci" ] || return 0
        [ -L "$dev/driver" ] || return 0
        drv="$(basename "$(readlink -f "$dev/driver")")"
        [ "$drv" = "amdgpu" ] || return 0
        if [ -w "$dev/power_dpm_force_performance_level" ]; then
          printf 'manual\n' > "$dev/power_dpm_force_performance_level" 2>/dev/null || true
        fi
        if [ -w "$dev/pp_power_profile_mode" ]; then
          printf '%s\n' "$profile" > "$dev/pp_power_profile_mode" 2>/dev/null || true
        fi
        if [ -w "$dev/power_dpm_force_performance_level" ]; then
          printf '%s\n' "$level" > "$dev/power_dpm_force_performance_level" 2>/dev/null || true
        fi
      }

      set_amd_gpu() {
        local disp_level="$1"
        local disp_profile="$2"
        local comp_level="$3"
        local comp_profile="$4"
        set_amd_gpu_dev "$display_pci" "$display_dev" "$disp_level" "$disp_profile"
        if [ -n "$compute_pci" ] && [ "$compute_pci" != "$display_pci" ]; then
          set_amd_gpu_dev "$compute_pci" "$compute_dev" "$comp_level" "$comp_profile"
        fi
      }

      set_intel_gpu() {
        local boost="$1"
        local card gt dir max_f min_f rpe_f
        for card in /sys/class/drm/card[0-9]*; do
          # i915 legacy top-level sysfs
          if [ -r "$card/gt_RP0_freq_mhz" ] && [ -w "$card/gt_boost_freq_mhz" ]; then
            max_f="$(cat "$card/gt_RP0_freq_mhz" 2>/dev/null || true)"
            min_f="$(cat "$card/gt_RPn_freq_mhz" 2>/dev/null || true)"
            rpe_f="$(cat "$card/gt_RP1_freq_mhz" 2>/dev/null || true)"
            if [ "$boost" = "high" ]; then
              [ -n "$max_f" ] && printf '%s\n' "$max_f" > "$card/gt_boost_freq_mhz" 2>/dev/null || true
              [ -n "$rpe_f" ] && [ -w "$card/gt_min_freq_mhz" ] && printf '%s\n' "$rpe_f" > "$card/gt_min_freq_mhz" 2>/dev/null || true
            else
              [ -n "$max_f" ] && printf '%s\n' "$max_f" > "$card/gt_boost_freq_mhz" 2>/dev/null || true
              [ -n "$min_f" ] && [ -w "$card/gt_min_freq_mhz" ] && printf '%s\n' "$min_f" > "$card/gt_min_freq_mhz" 2>/dev/null || true
            fi
          fi
          # i915 multi-GT sysfs (gt/gt*/rps_*)
          for gt in "$card"/gt/gt[0-9]*; do
            [ -d "$gt" ] || continue
            max_f="$(cat "$gt/rps_RP0_freq_mhz" 2>/dev/null || true)"
            min_f="$(cat "$gt/rps_RPn_freq_mhz" 2>/dev/null || true)"
            rpe_f="$(cat "$gt/rps_RP1_freq_mhz" 2>/dev/null || true)"
            [ -n "$max_f" ] && [ -w "$gt/rps_boost_freq_mhz" ] && printf '%s\n' "$max_f" > "$gt/rps_boost_freq_mhz" 2>/dev/null || true
            if [ "$boost" = "high" ]; then
              [ -n "$rpe_f" ] && [ -w "$gt/rps_min_freq_mhz" ] && printf '%s\n' "$rpe_f" > "$gt/rps_min_freq_mhz" 2>/dev/null || true
            else
              [ -n "$min_f" ] && [ -w "$gt/rps_min_freq_mhz" ] && printf '%s\n' "$min_f" > "$gt/rps_min_freq_mhz" 2>/dev/null || true
            fi
          done
          # xe driver sysfs (device/tile*/gt*/freq0/*)
          for dir in "$card"/device/tile[0-9]*/gt[0-9]*/freq0; do
            [ -d "$dir" ] || continue
            min_f="$(cat "$dir/rpn_freq" 2>/dev/null || true)"
            rpe_f="$(cat "$dir/rpe_freq" 2>/dev/null || true)"
            if [ "$boost" = "high" ]; then
              [ -n "$rpe_f" ] && [ -w "$dir/min_freq" ] && printf '%s\n' "$rpe_f" > "$dir/min_freq" 2>/dev/null || true
            else
              [ -n "$min_f" ] && [ -w "$dir/min_freq" ] && printf '%s\n' "$min_f" > "$dir/min_freq" 2>/dev/null || true
            fi
          done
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
        local disp_level="$1"
        local disp_profile="$2"
        local comp_level="$3"
        local comp_profile="$4"
        case "$gpu_vendor" in
          amd) set_amd_gpu "$disp_level" "$disp_profile" "$comp_level" "$comp_profile" ;;
          intel) set_intel_gpu "$comp_level" ;;
          nvidia) set_nvidia_gpu "$comp_level" ;;
          *) set_amd_gpu "$disp_level" "$disp_profile" "$comp_level" "$comp_profile"; set_intel_gpu "$comp_level" ;;
        esac
      }

      case "$mode" in
        game)
          set_cpu_mode performance performance
          apply_gpu_profile high 1 high 1
          ;;
        game-end-compute)
          set_cpu_mode powersave balance_performance
          apply_gpu_profile high 7 high 5
          ;;
        game-end-idle)
          set_cpu_mode powersave balance_performance
          apply_gpu_profile high 7 auto 5
          ;;
        compute)
          apply_gpu_profile high 7 high 5
          ;;
        idle)
          set_cpu_mode powersave balance_performance
          apply_gpu_profile high 7 auto 5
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

    # 8 GB 既定では物理 RAM の 100% を高速 LZ4 一次圧縮スワップとして割り当て、
    # ZRAM-RS v2 の正順多階層 (#0=lz4 -> #1=zstd -> #2=zstd@lvl5) で低遅延と高圧縮を両立する。
    # SP 高メモリモードでは設定値 (既定 30%) を使用する。
    zramSwap = {
      enable = true;
      algorithm = "lz4";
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
    # session.slice (コンポジタ・PipeWire・dbus-broker) は app.slice より優先保護し、
    # user@.service へ LimitNICE を許可して org.ringo.Shell@user.service が起動直後から Nice=-10 を適用できるようにする。
    systemd.services."user@".serviceConfig.LimitNICE = "-12";

    systemd.user.units."session.slice" = {
      overrideStrategy = "asDropin";
      text = ''
        [Slice]
        MemoryLow=${if hiMem then "512M" else "256M"}
        ManagedOOMMemoryPressure=auto
      '';
    };

    systemd.services.ringo-mm-tune = {
      description = "Apply Ringo mathematical MM tuning (MGLRU, mTHP, KSM, DAMON_RECLAIM)";
      wantedBy = [ "multi-user.target" ];
      after = [ "systemd-sysctl.service" ];
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
        ExecStart = "${ringoMmTune}/bin/ringo-mm-tune";
      };
    };

    systemd.services.ringo-zram-maintain = {
      description = "Ringo DFR-optimal ZRAM tiered recompression and zsmalloc compaction";
      serviceConfig = {
        Type = "oneshot";
        Nice = 19;
        IOSchedulingClass = "idle";
        CPUSchedulingPolicy = "idle";
        ExecStart = "${ringoZramMaintain}/bin/ringo-zram-maintain";
      };
    };

    systemd.timers.ringo-zram-maintain = {
      description = "Periodic idle-only ZRAM recompression and compaction timer";
      wantedBy = [ "timers.target" ];
      timerConfig = {
        OnBootSec = "3min";
        OnUnitActiveSec = "2min";
        RandomizedDelaySec = "15s";
      };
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
      "vm.dirty_writeback_centisecs" = 1500;
      "vm.dirty_expire_centisecs" = 3000;
      "vm.swappiness" = if hiMem then hiCfg.swappiness else 150;
      "vm.vfs_cache_pressure" = if hiMem then hiCfg.vfsCachePressure else 100;
      "vm.page-cluster" = 0;
      "vm.stat_interval" = 10;
      "kernel.nmi_watchdog" = 0;
      "kernel.timer_migration" = 1;
      "vm.watermark_scale_factor" = if hiMem then hiCfg.watermarkScaleFactor else 20;
      "vm.min_free_kbytes" = if hiMem then hiCfg.minFreeKbytes else 65536;
      "vm.compaction_proactiveness" = 20;
      "vm.max_map_count" = lib.mkIf (hiMem || sp.features.steamGaming) 2147483642;
    };

    services.ananicy = lib.mkIf (hiMem && hiCfg.ananicyEnable) {
      enable = true;
      package = pkgs.ananicy-cpp;
      rulesProvider = pkgs.ananicy-rules-cachyos;
      settings = {
        apply_cgroup = false;
        cgroup_realtime_workaround = false;
        check_freq = 15;
      };
      extraRules = [
        { name = "ringo-shell"; type = "LowLatency_RT"; }
        { name = "ringo-shell-ui"; nice = -5; ioclass = "best-effort"; }
        { name = "strata-runtime"; nice = 5; }
        { name = "strata-server"; nice = 5; }
        { name = "start_protected_game.exe"; type = "Game"; }
        { name = "EasyAntiCheat_EOS.exe"; type = "Game"; }
        { name = "EasyAntiCheat.exe"; type = "Game"; }
        { name = "BEService.exe"; type = "Game"; }
        { name = "steam-runtime-launcher-interface-0"; type = "Game"; }
      ];
    };

    ## ---- ストレージ ---------------------------------------------------------

    fileSystems."/".options = [ "noatime" ];

    # NVMe ドライブへ公式 Kyber I/O スケジューラと読み取りレイテンシ目標 (1ms) を自動適用。
    services.udev.extraRules = ''
      ACTION=="add|change", KERNEL=="nvme[0-9]n[0-9]", ATTR{queue/scheduler}="kyber", RUN+="${pkgs.bash}/bin/bash -c 'echo 1000000 > /sys%p/queue/iosched/read_lat_nsec 2>/dev/null || true'"
    '';

    # zram-generator が disksize を設定する前に多段 zstd 再圧縮スロットを事前登録。
    systemd.services."systemd-zram-setup@".serviceConfig.ExecStartPre = [
      "${ringoZramPreSetup}/bin/ringo-zram-pre-setup %i"
    ];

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
