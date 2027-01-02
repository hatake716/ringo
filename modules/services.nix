# modules/services.nix — 常駐サービス: オーディオ・印刷・レンダーファーム・
# 全文検索の索引・常駐アプリ。

{ config, lib, pkgs, ... }:

let
  sp = config.ringo.spMode;
  aecCfg = sp.settings.pipewireEchoCancel;
  pCfg = sp.settings.peripheralsAndCooling;
  gpuOn = sp.features.amdDualGpu;
  gpuCfg = sp.settings.amdDualGpu;
  gpuVendor = if gpuOn then gpuCfg.gpuVendor else "auto";
  wantBlendfarm = sp.features.peripheralsAndCooling && pCfg.blendfarmEnable;
  effectiveBlendfarmBackend =
    if pCfg.blendfarmComputeBackend == "auto" then
      (if gpuVendor == "amd" then "hip"
       else if gpuVendor == "nvidia" then "cuda"
       else if gpuVendor == "intel" then "oneapi"
       else "cpu")
    else
      pCfg.blendfarmComputeBackend;
  blendfarmBlenderPkg =
    if effectiveBlendfarmBackend == "hip" then
      pkgs.blender.override { rocmSupport = true; }
    else if effectiveBlendfarmBackend == "cuda" then
      pkgs.blender.override { cudaSupport = true; }
    else if effectiveBlendfarmBackend == "oneapi" then
      pkgs.blender.override { oneapiSupport = true; }
    else
      pkgs.blender;
  wantBlendfarmCidrFw = wantBlendfarm && pCfg.blendfarmOpenFirewall && (pCfg.blendfarmAllowedCidr != "");
  bfPortStr = toString pCfg.blendfarmPort;
  bfBroadcastStr = toString pCfg.blendfarmBroadcastPort;
  want32Bit = sp.features.steamGaming && sp.settings.steamGaming.enable32BitGraphics;
  clipcatdConfig = pkgs.writeText "clipcatd.toml" ''
    daemonize = false
    max_history = 100
    clear_history_on_start = false
    synchronize_selection_with_clipboard = true
    snippets = []

    [log]
    emit_journald = true
    emit_stdout = false
    emit_stderr = false
    level = "INFO"

    [watcher]
    enable_clipboard = true
    enable_primary = false
    enable_secondary = false
    sensitive_mime_types = ["x-kde-passwordManagerHint"]
    filter_text_min_length = 1
    filter_text_max_length = 20000000
    denied_text_regex_patterns = []
    capture_image = true
    filter_image_max_size = 5242880

    [grpc]
    enable_http = false
    enable_local_socket = true

    [dbus]
    enable = true

    [metrics]
    enable = false

    [desktop_notification]
    enable = false
  '';
in
{
  ## ---- オーディオ (PipeWire) ----------------------------------------------

  services.pipewire = {
    enable = true;
    # PulseAudio 互換と ALSA 互換 (32bit ゲーム含む) を PipeWire が提供する。
    pulse.enable = true;
    alsa.enable = true;
    alsa.support32Bit = want32Bit;

    # スピーカーから出た音をマイク入力から差し引く (WebRTC AEC, SP pipewireEchoCancel)。
    extraConfig.pipewire."99-echo-cancel" = lib.mkIf sp.features.pipewireEchoCancel {
      "context.modules" = [
        {
          name = "libpipewire-module-echo-cancel";
          args = {
            "monitor.mode" = true;
            "aec.args" = {
              "webrtc.gain_control" = aecCfg.gainControl;
              "webrtc.noise_suppression" = aecCfg.noiseSuppression;
              "webrtc.extended_filter" = aecCfg.extendedFilter;
              "webrtc.delay_agnostic" = aecCfg.delayAgnostic;
            };
            "capture.props" = {
              "node.name" = "echo_cancel_capture";
              "node.description" = "エコーキャンセル済みマイク";
            };
            "source.props" = {
              "node.name" = "echo_cancel_source";
              "node.description" = "マイク (エコーキャンセル済み)";
              "priority.session" = aecCfg.priority;
              "priority.driver" = aecCfg.priority;
            };
            "playback.props"."node.name" = "echo_cancel_playback";
            "sink.props"."node.description" = "エコーキャンセル用の出力";
          };
        }
      ];
    };
  };
  # オーディオプロセスがリアルタイム優先度を取得できるようにする。
  security.rtkit.enable = true;

  ## ---- 印刷 ----------------------------------------------------------------

  services.printing.enable = true;
  services.printing.startWhenNeeded = true;
  services.printing.drivers = [
    pkgs.gutenprint
    pkgs.brlaser
    pkgs.epson-escpr
  ];
  # 常駐のリモートプリンタ探索デーモン (cups-browsed) は停止し、印刷時のみ cups.socket 経由で起動。
  systemd.services.cups-browsed.enable = false;

  ## ---- Blender 分散レンダー (BlendFarm, SP peripheralsAndCooling) ---------

  services.blendfarm = lib.mkIf wantBlendfarm {
    enable = true;
    blenderPackage = blendfarmBlenderPkg;
    openFirewall = pCfg.blendfarmOpenFirewall && (pCfg.blendfarmAllowedCidr == "");
    serverConfig = {
      Port = pCfg.blendfarmPort;
      BroadcastPort = pCfg.blendfarmBroadcastPort;
    };
  };
  # .NET 8 (LogicReinc.BlendFarm.Server) の代わりに非 .NET の Rust 実装を起動する。
  # GPU レンダリング（HIP / CUDA / oneAPI / OpenCL）に対応するため video/render グループを付与。
  systemd.services.blendfarm-server = lib.mkIf wantBlendfarm {
    environment = lib.optionalAttrs (gpuOn && gpuVendor == "amd" && gpuCfg.hsaOverrideGfxVersion != "") {
      HSA_OVERRIDE_GFX_VERSION = gpuCfg.hsaOverrideGfxVersion;
    };
    serviceConfig = {
      ExecStart = lib.mkForce "${pkgs.localPackages.services-rs}/bin/blendfarm-server";
      SupplementaryGroups = [ "video" "render" ];
    };
  };
  environment.etc."ringo/blendfarm-node.json" = lib.mkIf wantBlendfarm {
    text = builtins.toJSON {
      schemaVersion = 1;
      port = pCfg.blendfarmPort;
      broadcastPort = pCfg.blendfarmBroadcastPort;
      openFirewall = pCfg.blendfarmOpenFirewall;
      allowedCidr = pCfg.blendfarmAllowedCidr;
      requestedBackend = pCfg.blendfarmComputeBackend;
      effectiveBackend = effectiveBlendfarmBackend;
      gpuVendor = gpuVendor;
    };
  };
  networking.firewall.extraCommands = lib.mkIf wantBlendfarmCidrFw (
    ''
      iptables -w -C INPUT -s ${pCfg.blendfarmAllowedCidr} -p tcp --dport ${bfPortStr} \
        -m comment --comment "BlendFarm LAN TCP" -j ACCEPT 2>/dev/null || \
        iptables -w -I INPUT -s ${pCfg.blendfarmAllowedCidr} -p tcp --dport ${bfPortStr} \
          -m comment --comment "BlendFarm LAN TCP" -j ACCEPT
    ''
    + lib.optionalString (pCfg.blendfarmBroadcastPort > 0) ''
      iptables -w -C INPUT -s ${pCfg.blendfarmAllowedCidr} -p udp --dport ${bfBroadcastStr} \
        -m comment --comment "BlendFarm LAN UDP" -j ACCEPT 2>/dev/null || \
        iptables -w -I INPUT -s ${pCfg.blendfarmAllowedCidr} -p udp --dport ${bfBroadcastStr} \
          -m comment --comment "BlendFarm LAN UDP" -j ACCEPT
    ''
  );
  networking.firewall.extraStopCommands = lib.mkIf wantBlendfarmCidrFw (
    ''
      iptables -w -D INPUT -s ${pCfg.blendfarmAllowedCidr} -p tcp --dport ${bfPortStr} \
        -m comment --comment "BlendFarm LAN TCP" -j ACCEPT 2>/dev/null || true
    ''
    + lib.optionalString (pCfg.blendfarmBroadcastPort > 0) ''
      iptables -w -D INPUT -s ${pCfg.blendfarmAllowedCidr} -p udp --dport ${bfBroadcastStr} \
        -m comment --comment "BlendFarm LAN UDP" -j ACCEPT 2>/dev/null || true
    ''
  );

  ## ---- ユーザーセッションの常駐アプリ --------------------------------------

  # クリップボードマネージャー (Rust 製 clipcat + clipboard-tray)。
  # 外観切替スクリプト (macos-appearance-apply) が copyq.service を try-restart する
  # 契約を保つためユニット名は copyq.service を維持する。
  systemd.user.services.copyq = {
    description = "Clipcat clipboard daemon (copyq-compatible unit)";
    after = [ "graphical-session.target" ];
    partOf = [ "graphical-session.target" ];
    wantedBy = [ "graphical-session.target" ];
    serviceConfig = {
      # GNOME Wayland は ext-data-control / wlr-data-control プロトコル未実装のため、
      # clipcatd と内部の arboard に XWayland (DISPLAY=:0) リスナーを選択させる。
      UnsetEnvironment = [ "WAYLAND_DISPLAY" "WAYLAND_SOCKET" ];
      ExecStartPre = "${pkgs.coreutils}/bin/mkdir -p %t/clipcat %C/clipcat";
      ExecStart = "${pkgs.clipcat}/bin/clipcatd --no-daemon --replace --config=${clipcatdConfig} --grpc-socket-path=%t/clipcat/grpc.sock --history-file=%C/clipcat/clipcatd-history";
      Restart = "on-failure";
      RestartSec = "5s";
    };
  };

  systemd.user.services.clipboard-tray = {
    description = "Clipboard history tray companion (Rust)";
    after = [ "graphical-session.target" "copyq.service" ];
    partOf = [ "graphical-session.target" ];
    wantedBy = [ "graphical-session.target" ];
    serviceConfig = {
      ExecStart = "${pkgs.localPackages.services-rs}/bin/clipboard-tray";
      Restart = "on-failure";
      RestartSec = "5s";
    };
  };

  # Dropbox (Flatpak 版) をログイン時に起動する (SP dropbox)。
  systemd.user.services.dropbox-flatpak = lib.mkIf (sp.features.dropbox && sp.settings.dropbox.autoStart) {
    description = "Dropbox Flatpak";
    after = [ "graphical-session.target" ];
    partOf = [ "graphical-session.target" ];
    wantedBy = [ "graphical-session.target" ];
    serviceConfig = {
      ExecStart = pkgs.flatpak + "/bin/flatpak run --branch=stable --arch=x86_64 --command=/app/bin/dropbox-launcher com.dropbox.Client";
      Restart = "on-failure";
      RestartSec = "10s";
    };
  };

  # AI 共有記憶 (agent-memory) GitHub 自動バックアップウォッチャー。
  # 既定保存先の github-backup.json またはカスタム保存先用マーカー (~/.config/agent-memory/github-watcher.enabled) が存在する場合に起動する。
  systemd.user.paths.agent-memory-github-backup = {
    description = "Watch agent-memory GitHub backup configuration";
    wantedBy = [ "default.target" ];
    pathConfig = {
      PathExists = [
        "%h/.local/share/agent-memory/github-backup.json"
        "%h/.config/agent-memory/github-watcher.enabled"
      ];
      Unit = "agent-memory-github-backup.service";
    };
  };

  systemd.user.services.agent-memory-github-backup = {
    description = "AI 共有記憶 GitHub 自動バックアップ監視 (agent-memory)";
    after = [ "network-online.target" ];
    unitConfig = {
      ConditionPathExists = [
        "|%h/.local/share/agent-memory/github-backup.json"
        "|%h/.config/agent-memory/github-watcher.enabled"
      ];
    };
    serviceConfig = {
      ExecStart = "${pkgs.localPackages.agent-memory-rs}/bin/agent-memory github watch";
      Restart = "on-failure";
      RestartSec = "10s";
      Nice = 10;
      IOSchedulingClass = "idle";
      MemoryHigh = "64M";
    };
  };
}
