{
  self,
  nixpkgs,
  nixpkgs-kernel,
  crane,
  home-manager,
  nix-flatpak,
}:

let
  lib = nixpkgs.lib;

  mkPkgsConfig = {
    allowUnfree = true;
    problems.handlers = {
      libguestfs.broken = "warn";
    };
  };

  mkKernelPkgs =
    system:
    import nixpkgs-kernel {
      inherit system;
      config = mkPkgsConfig;
    };

  mkOverlayFor =
    system:
    import ../pkgs/lib/mk-overlay.nix {
      inherit crane;
      kernelPkgs = mkKernelPkgs system;
    };

  mkStandalonePkgs =
    system:
    import nixpkgs {
      inherit system;
      config = mkPkgsConfig;
      overlays = [ (mkOverlayFor system) ];
    };

  mkHost =
    {
      hostDir,
      system ? "x86_64-linux",
      extraModules ? [ ],
      extraHomeModules ? [ ],
      defaultUserName ? "ringo",
      includeNixosAlias ? false,
    }:
    let
      installJsonPath = hostDir + "/ringo-install.json";
      hwConfigPath = hostDir + "/hardware-configuration.nix";
      spOverridesPath = hostDir + "/sp-mode-overrides.json";
      flatpakManifestPath = hostDir + "/flatpak-apps.json";
      localNixPath = hostDir + "/local.nix";

      ringoInstall = import ./install-config.nix {
        inherit lib defaultUserName;
        configPath = installJsonPath;
      };

      basePrimaryUserModule = import ../home/ringo-user.nix {
        userName = ringoInstall.userName;
        includeFlatpak = true;
      };

      primaryUserModule =
        if extraHomeModules == [ ] then
          basePrimaryUserModule
        else
          {
            imports = [ basePrimaryUserModule ] ++ extraHomeModules;
          };

      baseModules = [
        {
          nixpkgs.hostPlatform = system;
          nixpkgs.config = mkPkgsConfig;
          nixpkgs.overlays = lib.mkBefore [ (mkOverlayFor system) ];
        }
        nix-flatpak.nixosModules.nix-flatpak
        home-manager.nixosModules.home-manager
        ../configuration.nix
      ]
      ++ lib.optional (builtins.pathExists hwConfigPath) hwConfigPath
      ++ [
        {
          home-manager.useGlobalPkgs = true;
          home-manager.useUserPackages = true;
          home-manager.backupFileExtension = "backup";
          home-manager.extraSpecialArgs = { inherit nix-flatpak ringoInstall; };
          home-manager.users = {
            ${ringoInstall.userName} = primaryUserModule;
          } // lib.optionalAttrs ringoInstall.separateAdminUser {
            ${ringoInstall.adminName} = import ../home/ringo-user.nix {
              userName = ringoInstall.adminName;
              includeFlatpak = false;
            };
          };
        }
      ]
      ++ extraModules;

      mkSystem =
        modules:
        lib.nixosSystem {
          specialArgs = { inherit ringoInstall; };
          modules = baseModules ++ modules;
        };

      hostOverridesModules = [
        {
          ringo.spMode.overridesFile = lib.mkDefault (
            if builtins.pathExists spOverridesPath then spOverridesPath else null
          );
          ringo.flatpak.manifestFile = lib.mkDefault (
            if builtins.pathExists flatpakManifestPath then flatpakManifestPath else null
          );
        }
      ] ++ lib.optional (builtins.pathExists localNixPath) localNixPath;

      standardConfig = mkSystem hostOverridesModules;
      spConfig = mkSystem ([ ../profiles/ringo-sp.nix ] ++ hostOverridesModules);
      standardPureConfig = mkSystem [
        {
          ringo.spMode.enable = false;
          ringo.spMode.overridesFile = null;
          ringo.flatpak.manifestFile = null;
        }
      ];
    in
    {
      nixosConfigurations = {
        ringo = standardConfig;
        ringo-sp = spConfig;
        ringo-8gb = standardPureConfig;
      } // lib.optionalAttrs includeNixosAlias {
        nixos = spConfig;
      };
    };

  # ISO 同梱用のオフライン参照機 (UEFI+jp / UEFI デュアルブート / Legacy BIOS+us) を構築し、
  # system-path / fish-completions / xkb-validated / glibcLocales / grub2 を事前キャッシュする。
  mkInstalledRef =
    {
      system ? "x86_64-linux",
      overrides ? { },
    }:
    let
      refInstall =
        (import ./install-config.nix {
          inherit lib;
          configPath = null;
        })
        // {
          isInstalledHost = true;
          userName = "ringo";
          supportedLocales = [ "all" ];
        }
        // overrides;
    in
    lib.nixosSystem {
      specialArgs = { ringoInstall = refInstall; };
      modules = [
        {
          nixpkgs.hostPlatform = system;
          nixpkgs.config = mkPkgsConfig;
          nixpkgs.overlays = lib.mkBefore [ (mkOverlayFor system) ];
        }
        nix-flatpak.nixosModules.nix-flatpak
        home-manager.nixosModules.home-manager
        ../configuration.nix
        (nixpkgs + "/nixos/modules/installer/scan/not-detected.nix")
        {
          boot.initrd.availableKernelModules = lib.mkDefault [
            "nvme"
            "xhci_pci"
            "ahci"
            "usbhid"
            "usb_storage"
            "sd_mod"
          ];
          networking.useDHCP = lib.mkDefault true;
          hardware.enableRedistributableFirmware = lib.mkDefault true;
          home-manager.useGlobalPkgs = true;
          home-manager.useUserPackages = true;
          home-manager.backupFileExtension = "backup";
          home-manager.extraSpecialArgs = { inherit nix-flatpak; ringoInstall = refInstall; };
          home-manager.users.${refInstall.userName} = import ../home/ringo-user.nix {
            userName = refInstall.userName;
            includeFlatpak = true;
          };
          ringo.spMode.enable = false;
          ringo.spMode.overridesFile = null;
          ringo.flatpak.manifestFile = null;
          fileSystems."/" = lib.mkForce { device = "/dev/disk/by-label/RINGO_ROOT"; fsType = "ext4"; };
          fileSystems.${refInstall.efiMountPoint} = lib.mkIf (refInstall.bootMode == "uefi") (
            lib.mkForce { device = "/dev/disk/by-label/RINGO_EFI"; fsType = "vfat"; }
          );
        }
      ];
    };
in
{
  inherit
    mkHost
    mkInstalledRef
    mkKernelPkgs
    mkOverlayFor
    mkPkgsConfig
    mkStandalonePkgs
    ;
  kernelPkgs = mkKernelPkgs "x86_64-linux";
  mkOverlay = mkOverlayFor "x86_64-linux";
}
