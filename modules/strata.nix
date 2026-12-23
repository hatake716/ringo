# Strata uses the host's ROCm packages and keeps its models/configuration in
# takeshi's home directory. Loading ~40 GiB of model state is opt-in: `strata
# start` (or `strata web`) starts the user service when needed (SP strataAi).
{ config, lib, pkgs, ... }:

let
  sp = config.ringo.spMode;
  aiCfg = sp.settings.strataAi;
  strata = pkgs.localPackages.strata;
  lanPort = toString aiCfg.lanPort;
in
lib.mkIf sp.features.strataAi {
  environment.systemPackages = [ strata ];
  systemd.packages = [ strata ];

  # LAN アクセス: 指定 CIDR からの API ポートのみ許可。
  networking.firewall.extraCommands = lib.optionalString (aiCfg.lanAllowedCidr != "") ''
    iptables -w -C INPUT -s ${aiCfg.lanAllowedCidr} -p tcp --dport ${lanPort} \
      -m comment --comment "Strata LAN" -j ACCEPT 2>/dev/null || \
      iptables -w -I INPUT -s ${aiCfg.lanAllowedCidr} -p tcp --dport ${lanPort} \
        -m comment --comment "Strata LAN" -j ACCEPT
  '';
  networking.firewall.extraStopCommands = lib.optionalString (aiCfg.lanAllowedCidr != "") ''
    iptables -w -D INPUT -s ${aiCfg.lanAllowedCidr} -p tcp --dport ${lanPort} \
      -m comment --comment "Strata LAN" -j ACCEPT 2>/dev/null || true
  '';
}
