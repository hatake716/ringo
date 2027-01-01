# modules/maintenance.nix — Nix ストアの手入れと、ログ・ダンプの上限管理。

{ config, lib, pkgs, ... }:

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
  ## ---- Nix そのものの設定 (RNIX 純 Rust 実装) ------------------------------

  # C++ Nix の完全ドロップイン代替として純 Rust 製 RNIX を既定採用する。
  # nixos-rebuild / nixos-option / nixos-version も RNIX 実装に統一し、
  # 上流ラッパーとのバイナリ重複を排除する。
  nix.package = lib.mkDefault pkgs.localPackages.rnix;
  system.tools.nixos-rebuild.enable = lib.mkDefault false;
  system.tools.nixos-option.enable = lib.mkDefault false;
  system.tools.nixos-version.enable = lib.mkDefault false;

  nix.settings.experimental-features = [ "nix-command" "flakes" ];

  # 8 GB 既定では LTO 廃止により省メモリ化されたため max-jobs = 1 / cores = 4 で
  # OOM を防ぎつつビルドを高速化する。
  nix.settings.max-jobs = maxJobsParsed;
  nix.settings.cores = if hiMem then hiCfg.nixCores else 4;
  nix.settings.auto-optimise-store = if hiMem then hiCfg.autoOptimiseStore else false;
  nix.settings.keep-outputs = if hiMem then hiCfg.nixKeepOutputs else false;
  nix.settings.keep-derivations = true;
  nix.settings.download-buffer-size = if hiMem then 134217728 else 33554432;

  # Ringo 独自パッケージの公開バイナリキャッシュ (GitHub Releases)。
  # Priority: 50 (cache.nixos.org の 40 より低い) により、上流 nixpkgs は
  # cache.nixos.org から取得し、独自パッケージのみ GitHub Releases を参照する。
  # キャッシュミスや到達不能時は fallback = true でローカルビルドへ自動移行する。
  nix.settings.extra-substituters = [
    "https://github.com/hatake716/ringo/releases/download/nix-cache"
  ];
  nix.settings.extra-trusted-public-keys = [
    "ringo-cache-1:TxVMv+0+vwiJc53NRkX8wsuT8vz7XOYOiZPqjZD3FUo="
  ];
  nix.settings.fallback = true;
  nix.settings.http-connections = 10;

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

  ## ---- man-db 更新の遅延実行 -----------------------------------------------
  # 起動クリティカルパス上の大量 I/O (約 1.8s / 174 MiB) を避けるためタイマー起動へ移行する。
  systemd.services.mandb.wantedBy = lib.mkForce [ ];
  systemd.timers.mandb = {
    description = "Periodic man-db cache update";
    wantedBy = [ "timers.target" ];
    timerConfig = {
      OnBootSec = "3min";
      OnUnitActiveSec = "1d";
      AccuracySec = "1min";
      Unit = "mandb.service";
    };
  };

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
