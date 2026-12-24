# modules/maintenance.nix — Nix ストアの手入れと、ログ・ダンプの上限管理。

{ config, lib, ... }:

let
  sp = config.ringo.spMode;
  hiMem = sp.features.highMemoryTuning;
  hiCfg = sp.settings.highMemoryTuning;
  maxJobsParsed =
    if !hiMem then
      1
    else if hiCfg.nixMaxJobs == "auto" then
      "auto"
    else
      lib.toInt hiCfg.nixMaxJobs;
in
{
  ## ---- Nix そのものの設定 --------------------------------------------------

  nix.settings.experimental-features = [ "nix-command" "flakes" ];

  # 8 GB 既定では LTO 廃止により省メモリ化されたため max-jobs = 1 / cores = 4 で
  # OOM を防ぎつつビルドを高速化する。
  nix.settings.max-jobs = maxJobsParsed;
  nix.settings.cores = if hiMem then hiCfg.nixCores else 4;
  nix.settings.auto-optimise-store = if hiMem then hiCfg.autoOptimiseStore else false;
  nix.settings.download-buffer-size = if hiMem then 134217728 else 33554432;

  systemd.services.nix-daemon.serviceConfig = lib.mkIf (!hiMem) {
    MemoryHigh = "5G";
    OOMScoreAdjust = 500;
  };

  nix.gc.automatic = true;
  nix.gc.dates = "weekly";
  nix.gc.options = "--delete-older-than 30d";

  nix.optimise.automatic = true;
  nix.optimise.dates = [ "weekly" ];

  systemd.services.nix-gc.serviceConfig.ExecStartPre = [
    "${config.nix.package}/bin/nix-env --profile /nix/var/nix/profiles/system --delete-generations +10"
  ];

  ## ---- SSD の TRIM ---------------------------------------------------------

  services.fstrim.enable = true;

  ## ---- ログとクラッシュダンプの上限 ----------------------------------------

  services.journald.settings.Journal = {
    SystemMaxUse = if hiMem then hiCfg.journalSystemMaxUse else "512M";
    SystemKeepFree = if hiMem then "5G" else "1G";
    RuntimeMaxUse = if hiMem then hiCfg.journalRuntimeMaxUse else "64M";
    RuntimeKeepFree = if hiMem then "1G" else "256M";
  };

  systemd.coredump.settings.Coredump = {
    Storage = "external";
    Compress = true;
    ExternalSizeMax = if hiMem then "512M" else "128M";
    MaxUse = if hiMem then "1G" else "256M";
    KeepFree = if hiMem then "5G" else "1G";
  };
}
