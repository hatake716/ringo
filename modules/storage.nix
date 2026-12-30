# OS の再インストールでも引き継ぐ追加データディスクおよび複数ソフトウェア RAID (SP extraStorage)。
# / と /boot はインストール先で生成した hardware-configuration.nix が持つ。
{ config, pkgs, lib, ... }:

let
  sp = config.ringo.spMode;
  stCfg = sp.settings.extraStorage;

  validMounts = builtins.filter (m: m.mountPoint != "" && m.device != "") stCfg.mounts;
  validRaids = builtins.filter (r: r.deviceName != "" && r.uuid != "") stCfg.raidArrays;

  normalizeDevice = dev:
    if lib.hasPrefix "/" dev
      || lib.hasPrefix "UUID=" dev
      || lib.hasPrefix "LABEL=" dev
      || lib.hasPrefix "PARTUUID=" dev
      || lib.hasPrefix "PARTLABEL=" dev
    then dev
    else "UUID=${dev}";

  parseMountOptions = m:
    let
      rawList = builtins.filter (s: s != "") (map lib.strings.trim (lib.splitString "," m.options));
      base = if rawList == [ ] then [ "rw" "nofail" "noatime" ] else rawList;
      withHide = if m.hideInFileManager && !(builtins.elem "x-gvfs-hide" base) then base ++ [ "x-gvfs-hide" ] else base;
    in
    withHide;

  raidLevelModule = level:
    if level == "raid0" then "raid0"
    else if level == "raid1" then "raid1"
    else if level == "raid10" then "raid10"
    else "raid456"; # raid5 / raid6

  raidModules =
    lib.unique (
      lib.optionals (validRaids != [ ]) [ "md_mod" ]
      ++ map (r: raidLevelModule r.level) validRaids
    );

  mdadmArrayLines = lib.concatMapStringsSep "\n" (r:
    let
      metaPart = lib.optionalString (r.metadata != "") " metadata=${r.metadata}";
      namePart = lib.optionalString (r.arrayName != "") " name=${r.arrayName}";
    in
    "ARRAY ${r.deviceName}${metaPart} UUID=${r.uuid}${namePart}"
  ) validRaids;
in
lib.mkIf sp.features.extraStorage {
  boot.swraid.enable = validRaids != [ ];
  boot.swraid.mdadmConf = lib.mkIf (validRaids != [ ]) ''
    ${mdadmArrayLines}
    PROGRAM ${pkgs.writeShellScript "mdadm-monitor" ''
      exec ${pkgs.util-linux}/bin/logger -p daemon.warning -t mdadm -- "$@"
    ''}
  '';

  boot.initrd.availableKernelModules = lib.mkIf stCfg.deferAhciToStage2 {
    ahci = lib.mkForce false;
    ata_piix = lib.mkForce false;
    sata_nv = lib.mkForce false;
    sata_via = lib.mkForce false;
    sata_sis = lib.mkForce false;
    sata_uli = lib.mkForce false;
    pata_marvell = lib.mkForce false;
    md_mod = lib.mkForce false;
    raid0 = lib.mkForce false;
    raid1 = lib.mkForce false;
    raid10 = lib.mkForce false;
    raid456 = lib.mkForce false;
  };
  boot.kernelModules = raidModules;
  # Stage-2 udev による ahci の即時ロードを抑止し、vfat/r8169 等が
  # ata1..ata6 のグローバル async domain 完了を待つ 2.6 秒のストールを防ぐ。
  boot.blacklistedKernelModules = lib.mkIf stCfg.deferAhciToStage2 [ "ahci" ];

  systemd.services.ringo-ahci-deferred = lib.mkIf stCfg.deferAhciToStage2 {
    description = "Deferred AHCI SATA controller probe after boot critical path";
    wantedBy = [ "graphical.target" ];
    after = [ "local-fs.target" "NetworkManager.service" "greetd.service" ];
    serviceConfig = {
      Type = "simple";
      ExecStart = "${pkgs.kmod}/bin/modprobe ahci";
    };
  };

  boot.supportedFilesystems = lib.optionals stCfg.enableNtfsExfatSupport [ "ntfs" "exfat" ];

  services.smartd.enable = stCfg.enableSmartd;
  services.btrfs.autoScrub.enable = stCfg.enableBtrfsScrub;

  environment.systemPackages =
    lib.optionals stCfg.enableSmartd [ pkgs.smartmontools ]
    ++ lib.optionals stCfg.enableBtrfsScrub [ pkgs.btrfs-progs ]
    ++ lib.optionals stCfg.enableNtfsExfatSupport [ pkgs.ntfs3g pkgs.exfatprogs pkgs.dosfstools ];

  environment.etc."ringo/backup-uuid" = lib.mkIf (stCfg.backupUuid != "") {
    text = "${stCfg.backupUuid}\n";
    mode = "0644";
  };

  fileSystems = builtins.listToAttrs (map (m: {
    name = m.mountPoint;
    value = {
      device = lib.mkDefault (normalizeDevice m.device);
      fsType = lib.mkDefault m.fsType;
      options = parseMountOptions m;
    };
  }) validMounts);
}
