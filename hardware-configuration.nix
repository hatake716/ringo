# Generic placeholder hardware-configuration.nix for Ringo OS.
#
# - When installing via the Ringo Installer ISO (`#installer-iso`), this file is
#   automatically overwritten with the output of `nixos-generate-config`.
# - When installing manually on an existing machine, replace this file with your
#   own `/etc/nixos/hardware-configuration.nix`.
{ config, lib, modulesPath, ... }:

{
  imports = [
    (modulesPath + "/installer/scan/not-detected.nix")
  ];

  boot.initrd.availableKernelModules = lib.mkDefault [
    "nvme"
    "xhci_pci"
    "ahci"
    "usbhid"
    "usb_storage"
    "sd_mod"
  ];
  boot.initrd.kernelModules = lib.mkDefault [ ];
  boot.kernelModules = lib.mkDefault [ ];
  boot.extraModulePackages = lib.mkDefault [ ];

  fileSystems."/" = {
    device = lib.mkDefault "/dev/disk/by-label/RINGO_ROOT";
    fsType = lib.mkDefault "ext4";
  };

  fileSystems."/boot" = {
    device = lib.mkDefault "/dev/disk/by-label/RINGO_EFI";
    fsType = lib.mkDefault "vfat";
    options = lib.mkDefault [ "fmask=0077" "dmask=0077" ];
  };

  networking.useDHCP = lib.mkDefault true;
  nixpkgs.hostPlatform = lib.mkDefault "x86_64-linux";
  hardware.enableRedistributableFirmware = lib.mkDefault true;
}
