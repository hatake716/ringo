{
  description = "Ringo OS — Pure Rust Wayland Desktop Environment, Custom Apps & NixOS Distribution";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  inputs.nixpkgs-kernel.url = "github:NixOS/nixpkgs/nixos-unstable";

  inputs.crane.url = "github:ipetkov/crane";

  inputs.home-manager = {
    url = "github:nix-community/home-manager/master";
    inputs.nixpkgs.follows = "nixpkgs";
  };

  inputs.nix-flatpak.url = "github:gmodena/nix-flatpak";

  outputs = { self, nixpkgs, nixpkgs-kernel, home-manager, nix-flatpak, crane }:
    let
      lib = nixpkgs.lib;
      kernelPkgs = import nixpkgs-kernel {
        system = "x86_64-linux";
        config = {
          allowUnfree = true;
          problems.handlers = {
            libguestfs.broken = "warn";
          };
        };
      };
      mkOverlay = import ./pkgs/lib/mk-overlay.nix {
        inherit crane kernelPkgs;
      };
      ringoInstall = import ./lib/install-config.nix {
        inherit lib;
        configPath = ./ringo-install.json;
      };
      primaryUserModule = import ./home/ringo-user.nix {
        userName = ringoInstall.userName;
        includeFlatpak = true;
      };
      baseModules = [
        {
          nixpkgs.hostPlatform = "x86_64-linux";
          nixpkgs.config = {
            allowUnfree = true;
            problems.handlers = {
              libguestfs.broken = "warn";
            };
          };
        }
        {
          nixpkgs.overlays = lib.mkBefore [ mkOverlay ];
        }
        nix-flatpak.nixosModules.nix-flatpak
        home-manager.nixosModules.home-manager
        ./configuration.nix
        {
          home-manager.useGlobalPkgs = true;
          home-manager.useUserPackages = true;
          home-manager.backupFileExtension = "backup";
          home-manager.extraSpecialArgs = { inherit nix-flatpak ringoInstall; };
          home-manager.users = {
            ${ringoInstall.userName} = primaryUserModule;
          } // lib.optionalAttrs ringoInstall.separateAdminUser {
            ${ringoInstall.adminName} = import ./home/ringo-user.nix {
              userName = ringoInstall.adminName;
              includeFlatpak = false;
            };
          };
        }
      ];

      mkSystem = extraModules: nixpkgs.lib.nixosSystem {
        specialArgs = { inherit ringoInstall; };
        modules = baseModules ++ extraModules;
      };

      # Default Ringo: RAM 8 GB standard profile + optional sp-mode-overrides.json.
      standardConfig = mkSystem [
        {
          ringo.spMode.overridesFile = lib.mkDefault (
            if builtins.pathExists ./sp-mode-overrides.json then
              ./sp-mode-overrides.json
            else
              null
          );
          ringo.flatpak.manifestFile = lib.mkDefault (
            if builtins.pathExists ./flatpak-apps.json then
              ./flatpak-apps.json
            else
              null
          );
        }
      ];

      # Pure 8 GB reference profile (ignores overridesFile / manifestFile).
      standardPureConfig = mkSystem [
        {
          ringo.spMode.enable = false;
          ringo.spMode.overridesFile = null;
          ringo.flatpak.manifestFile = null;
        }
      ];

      # Ringo SP Mode: Workstation / Desktop extended profile.
      spConfig = mkSystem [
        ./profiles/ringo-sp.nix
        {
          ringo.spMode.overridesFile = lib.mkDefault (
            if builtins.pathExists ./sp-mode-overrides.json then
              ./sp-mode-overrides.json
            else
              null
          );
          ringo.flatpak.manifestFile = lib.mkDefault (
            if builtins.pathExists ./flatpak-apps.json then
              ./flatpak-apps.json
            else
              null
          );
        }
      ];

      # Pre-seeded offline reference systems for the hybrid UEFI / Legacy BIOS installer ISO.
      mkInstalledRef = overrides:
        let
          refInstall = (import ./lib/install-config.nix {
            inherit lib;
            configPath = null;
          }) // {
            isInstalledHost = true;
            userName = "ringo";
            supportedLocales = [ "all" ];
          } // overrides;
        in
        nixpkgs.lib.nixosSystem {
          specialArgs = { ringoInstall = refInstall; };
          modules = [
            {
              nixpkgs.hostPlatform = "x86_64-linux";
              nixpkgs.config = {
                allowUnfree = true;
                problems.handlers = {
                  libguestfs.broken = "warn";
                };
              };
              nixpkgs.overlays = lib.mkBefore [ mkOverlay ];
            }
            nix-flatpak.nixosModules.nix-flatpak
            home-manager.nixosModules.home-manager
            ./configuration.nix
            {
              home-manager.useGlobalPkgs = true;
              home-manager.useUserPackages = true;
              home-manager.backupFileExtension = "backup";
              home-manager.extraSpecialArgs = { inherit nix-flatpak; ringoInstall = refInstall; };
              home-manager.users.${refInstall.userName} = import ./home/ringo-user.nix {
                userName = refInstall.userName;
                includeFlatpak = true;
              };
              ringo.spMode.enable = false;
              ringo.spMode.overridesFile = null;
              ringo.flatpak.manifestFile = null;
              fileSystems."/" = lib.mkForce { device = "/dev/disk/by-label/RINGO_ROOT"; fsType = "ext4"; };
              fileSystems.${refInstall.efiMountPoint} = lib.mkIf (refInstall.bootMode == "uefi") (lib.mkForce { device = "/dev/disk/by-label/RINGO_EFI"; fsType = "vfat"; });
            }
          ];
        };

      ringo8gbInstalledUefiJp = mkInstalledRef {
        language = "ja";
        defaultLocale = "ja_JP.UTF-8";
        keyboardLayout = "jp";
        xkbLayout = "jp";
        xkbModel = "jp106";
        consoleKeyMap = "jp106";
        bootMode = "uefi";
        grubDevice = null;
        dualBoot = false;
        efiMountPoint = "/boot";
      };

      ringo8gbInstalledUefiDualBoot = mkInstalledRef {
        language = "ja";
        defaultLocale = "ja_JP.UTF-8";
        keyboardLayout = "jp";
        xkbLayout = "jp";
        xkbModel = "jp106";
        consoleKeyMap = "jp106";
        bootMode = "uefi";
        grubDevice = null;
        dualBoot = true;
        efiMountPoint = "/boot/efi";
      };

      ringo8gbInstalledBiosUs = mkInstalledRef {
        language = "en";
        defaultLocale = "en_US.UTF-8";
        keyboardLayout = "us";
        xkbLayout = "us";
        xkbModel = "pc105";
        consoleKeyMap = "us";
        bootMode = "bios";
        grubDevice = "/dev/sda";
        dualBoot = true;
        efiMountPoint = "/boot";
      };

      # Ringo OS hybrid UEFI / Legacy BIOS interactive installer ISO.
      installerConfig = nixpkgs.lib.nixosSystem {
        specialArgs = {
          inherit nixpkgs nixpkgs-kernel crane home-manager nix-flatpak ringo8gbInstalledUefiJp ringo8gbInstalledUefiDualBoot ringo8gbInstalledBiosUs;
          ringo8gbSystem = standardPureConfig;
          spPkgs = spConfig.pkgs;
        };
        modules = [
          {
            nixpkgs.hostPlatform = "x86_64-linux";
            nixpkgs.config = {
              allowUnfree = true;
              problems.handlers = {
                libguestfs.broken = "warn";
              };
            };
            nixpkgs.overlays = lib.mkBefore [ mkOverlay ];
          }
          ./installer/iso.nix
        ];
      };
    in
    {
      overlays.default = mkOverlay;

      # Reusable NixOS modules for importing Ringo into another NixOS flake.
      nixosModules =
        let
          defaultRingoInstall = import ./lib/install-config.nix {
            inherit lib;
            configPath = null;
          };
        in
        {
          # Ringo Desktop Environment + custom desktop apps (requires no Ringo OS base takeover).
          ringo = {
            imports = [
              ./modules/ringo-profile.nix
              ./desktop
            ];
            _module.args.ringoInstall = lib.mkDefault defaultRingoInstall;
            nixpkgs.overlays = lib.mkBefore [ mkOverlay ];
            ringo.spMode.enable = lib.mkDefault false;
            ringo.spMode.overridesFile = lib.mkDefault null;
          };

          # Full Ringo OS (OS base modules + Ringo Desktop, without hardware-configuration.nix).
          ringo-os = {
            imports = [
              nix-flatpak.nixosModules.nix-flatpak
              home-manager.nixosModules.home-manager
              ./modules
              ./desktop
            ];
            _module.args.ringoInstall = lib.mkDefault defaultRingoInstall;
            nixpkgs.overlays = lib.mkBefore [ mkOverlay ];
            users.users.${defaultRingoInstall.userName}.isNormalUser = lib.mkDefault true;
            home-manager.useGlobalPkgs = lib.mkDefault true;
            home-manager.useUserPackages = lib.mkDefault true;
            home-manager.sharedModules = [ nix-flatpak.homeManagerModules.nix-flatpak ];
            home-manager.extraSpecialArgs = lib.mkDefault {
              inherit nix-flatpak;
              ringoInstall = defaultRingoInstall;
            };
            home-manager.users.${defaultRingoInstall.userName} = import ./home/ringo-user.nix {
              userName = defaultRingoInstall.userName;
              includeFlatpak = false;
            };
            ringo.spMode.enable = lib.mkDefault false;
            ringo.spMode.overridesFile = lib.mkDefault null;
            ringo.flatpak.manifestFile = lib.mkDefault null;
          };

          default = self.nixosModules.ringo;
        };

      packages.x86_64-linux = spConfig.pkgs.localPackages // {
        installer-iso = installerConfig.config.system.build.isoImage;
      };

      checks.x86_64-linux = import ./pkgs/lib/checks.nix {
        pkgs = spConfig.pkgs;
      };

      devShells.x86_64-linux = {
        default = spConfig.pkgs.mkShell {
          packages = with spConfig.pkgs; [
            cargo
            rustc
            rust-analyzer
            clippy
            pkg-config
            mold
            sccache
            nix-fast-build
          ];
          shellHook = ''
            export RUSTC_WRAPPER="${spConfig.pkgs.sccache}/bin/sccache"
          '';
        };
        kernel = kernelPkgs.mkShell {
          nativeBuildInputs =
            (spConfig.pkgs.localPackages.linux-ringo.nativeBuildInputs or [ ])
            ++ [
              kernelPkgs.ccache
              kernelPkgs.zstd
              kernelPkgs.pahole
            ];
        };
      };

      nixosConfigurations = {
        ringo = standardConfig;
        ringo-sp = spConfig;
        ringo-8gb = standardPureConfig;
        ringo-installer = installerConfig;
      };
    };
}
