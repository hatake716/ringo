# modules/network.nix — ネットワーク: NetworkManager・DNS・TCP 調整・ファイアウォール・
# SSH・Tailscale。

{ config, lib, pkgs, ringoInstall, ... }:

let
  sp = config.ringo.spMode;
  deskNet = sp.features.wifiDisabledDesktopNet;
  netCfg = sp.settings.wifiDisabledDesktopNet;
  lanInterface = netCfg.lanInterface;
  tcpBufBytes = (if deskNet then netCfg.tcpMaxBufMiB else 8) * 1024 * 1024;
  hasBlockedMac = deskNet && netCfg.blockedMac != "";

  blockedMacRuleArgs = ''
    blocked_mac_drop=(-m mac --mac-source ${netCfg.blockedMac}
      -m comment --comment "Blocked MAC" -j DROP)
    blocked_mac_log=(-m mac --mac-source ${netCfg.blockedMac}
      -m pkttype --pkt-type unicast
      -m limit --limit 10/second --limit-burst 50
      -m comment --comment "Blocked MAC"
      -j LOG --log-level info --log-prefix "refused packet: ")
  '';
  sshSourceFlag = lib.optionalString (netCfg.sshAllowedCidr != "") " -s ${netCfg.sshAllowedCidr}";
in
{
  imports = [ ./network-access-monitor.nix ./outbound-monitor.nix ];

  config = lib.mkMerge [
  {
    networking.hostName = ringoInstall.hostName;
    networking.networkmanager.enable = true;
    # ノート PC の Intel / Realtek / MediaTek Wi-Fi で省電力バグによるスキャン失敗や切断を防ぐ。
    networking.networkmanager.wifi.powersave = lib.mkDefault false;
    environment.systemPackages = lib.optionals (!deskNet) [ pkgs.iw ];

    systemd.services.NetworkManager-wait-online.enable = false;
    systemd.services.ModemManager.enable = false;

    # 時刻同期は地域に応じた NTP サーバーから (既定は NICT 日本標準時、Rust 製 ntpd-rs)。
    networking.timeServers = ringoInstall.ntpServers;
    services.ntpd-rs = {
      enable = true;
      useNetworkingTimeServers = false;
      settings.source = map (address: {
        mode = "pool";
        inherit address;
      }) config.networking.timeServers;
    };

    ## ---- DNS (systemd-resolved でキャッシュ) ---------------------------------
    services.resolved.enable = true;
    services.resolved.settings.Resolve = {
      DNS = [
        "1.1.1.1"
        "1.0.0.1"
        "2606:4700:4700::1111"
        "2606:4700:4700::1001"
        "8.8.8.8"
        "8.8.4.4"
        "2001:4860:4860::8888"
        "2001:4860:4860::8844"
      ];
      MulticastDNS = false;
      LLMNR = false;
      StaleRetentionSec = "1d";
    };

    ## ---- TCP (BBR + 省メモリ / デスクトップ自動切替) ------------------------
    boot.kernelModules = [ "tcp_bbr" ];
    boot.kernel.sysctl = {
      "net.core.default_qdisc" = "fq";
      "net.ipv4.tcp_congestion_control" = "bbr";
      "net.ipv4.tcp_wmem" = "4096 65536 ${toString tcpBufBytes}";
      "net.core.rmem_max" = tcpBufBytes;
      "net.core.wmem_max" = tcpBufBytes;
      "net.ipv4.tcp_notsent_lowat" = 131072;
      "net.ipv4.tcp_fastopen" = 3;
      "net.ipv4.tcp_slow_start_after_idle" = 0;
      "net.ipv4.tcp_mtu_probing" = 1;
    };

    ## ---- ファイアウォール ----------------------------------------------------
    networking.firewall.enable = true;
    networking.firewall.checkReversePath = "strict";
    # 53317 = LocalSend (SP androidContinuity が有効なときのみ開放)。
    networking.firewall.allowedTCPPorts = lib.optionals sp.features.androidContinuity [ 53317 ];
    networking.firewall.allowedUDPPorts = lib.optionals sp.features.androidContinuity [ 53317 ];

    ## ---- Tailscale (メッシュ VPN, SP tailscale) ------------------------------
    services.tailscale.enable = sp.features.tailscale;

    ## ---- mDNS (.local 名前解決・プリンター探索) ------------------------------
    services.avahi.enable = true;
    services.avahi.nssmdns4 = true;
    services.avahi.openFirewall = true;
  }

  # SP wifiDisabledDesktopNet: 有線専用デスクトップ向け最適化・MAC 遮断・LAN 限定 SSH。
  (lib.mkIf deskNet {
    systemd.services.wpa_supplicant.enable = lib.mkIf netCfg.disableWpaSupplicant false;

    boot.kernel.sysctl = {
      "net.core.netdev_max_backlog" = 16384;
      "net.core.netdev_budget" = 600;
      "net.core.netdev_budget_usecs" = 8000;
      "net.core.rps_sock_flow_entries" = 32768;
    };

    services.udev.extraRules = ''
      SUBSYSTEM=="net", ACTION=="add", KERNEL=="${lanInterface}", ATTR{tx_queue_len}="4096", ATTR{queues/rx-0/rps_cpus}="ffff", ATTR{queues/rx-0/rps_flow_cnt}="4096"
    '';

    networking.firewall.extraCommands =
      lib.optionalString netCfg.enableSsh ''
        iptables -w -A nixos-fw -i ${lanInterface}${sshSourceFlag} -p tcp --dport 22 -j nixos-fw-accept
      ''
      + lib.optionalString hasBlockedMac (blockedMacRuleArgs + ''
        for firewall_cmd in iptables ip6tables; do
          "$firewall_cmd" -w -t mangle -C PREROUTING "''${blocked_mac_drop[@]}" 2>/dev/null ||
            "$firewall_cmd" -w -t mangle -I PREROUTING 1 "''${blocked_mac_drop[@]}"
          "$firewall_cmd" -w -t mangle -C PREROUTING "''${blocked_mac_log[@]}" 2>/dev/null ||
            "$firewall_cmd" -w -t mangle -I PREROUTING 1 "''${blocked_mac_log[@]}"
        done
      '');

    networking.firewall.extraStopCommands = lib.optionalString hasBlockedMac (blockedMacRuleArgs + ''
      for firewall_cmd in iptables ip6tables; do
        "$firewall_cmd" -w -t mangle -D PREROUTING "''${blocked_mac_log[@]}" 2>/dev/null || true
        "$firewall_cmd" -w -t mangle -D PREROUTING "''${blocked_mac_drop[@]}" 2>/dev/null || true
      done
    '');
  })

  (lib.mkIf (deskNet && netCfg.enableSsh) {
    environment.etc."ssh/sshd-lan.conf".text = "ListenAddress 0.0.0.0 rdomain ${lanInterface}\n";
    systemd.services.sshd = {
      requires = [ "sys-subsystem-net-devices-${lanInterface}.device" ];
      after = [ "sys-subsystem-net-devices-${lanInterface}.device" ];
      restartTriggers = [ config.environment.etc."ssh/sshd-lan.conf".source ];
    };
    services.openssh.enable = true;
    services.openssh.openFirewall = false;
    services.openssh.extraConfig = ''
      ListenAddress 127.0.0.1 rdomain lo
      ListenAddress ::1 rdomain lo
      Include /etc/ssh/sshd-lan.conf
    '';
    services.openssh.settings.PasswordAuthentication = true;
    services.openssh.settings.PermitRootLogin = "no";
    services.openssh.settings.Macs = [
      "hmac-sha2-512-etm@openssh.com"
      "hmac-sha2-256-etm@openssh.com"
      "umac-128-etm@openssh.com"
      "hmac-sha2-512"
      "hmac-sha2-256"
    ];
  })
  ];
}
