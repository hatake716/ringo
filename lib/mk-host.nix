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

  mkGpuccFor =
    system: gpuccSrc: gpuArch:
    (mkKernelPkgs system).callPackage gpuccSrc {
      inherit gpuArch;
    };

  mkOverlayWith =
    {
      system,
      useGpuccKernel ? false,
      gpucc ? null,
    }:
    import ../pkgs/lib/mk-overlay.nix {
      inherit crane useGpuccKernel gpucc;
      kernelPkgs = mkKernelPkgs system;
    };

  mkOverlayFor = system: mkOverlayWith { inherit system; };

  mkStandalonePkgsWith =
    {
      system ? "x86_64-linux",
      useGpuccKernel ? false,
      gpucc ? null,
    }:
    import nixpkgs {
      inherit system;
      config = mkPkgsConfig;
      overlays = [
        (mkOverlayWith {
          inherit system useGpuccKernel gpucc;
        })
      ];
    };

  mkStandalonePkgs = system: mkStandalonePkgsWith { inherit system; };

  mkHost =
    {
      hostDir,
      system ? "x86_64-linux",
      extraModules ? [ ],
      extraHomeModules ? [ ],
      defaultUserName ? "ringo",
      includeNixosAlias ? false,
      useGpuccKernel ? false,
      gpuccSrc ? null,
      gpuccArch ? "gfx1101",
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

      commonModules = [
        nix-flatpak.nixosModules.nix-flatpak
        home-manager.nixosModules.home-manager
        ../configuration.nix
      ]
      ++ lib.optional (builtins.pathExists hwConfigPath) hwConfigPath
      ++ [
        (
          {
            config,
            pkgs,
            utils,
            ...
          }:
          let
            hmUsers =
              [ ringoInstall.userName ]
              ++ lib.optional ringoInstall.separateAdminUser ringoInstall.adminName;
          in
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

            # RNIX の `nix-env -q` は C++ Nix と異なり初回実行時に
            # `$HOME/.local/state/nix/profiles` を暗黙作成しないため、
            # 新規インストール直後の初回起動で `home-manager-<user>.service` が
            # 失敗しないよう事前にディレクトリ作成を保証する。
            systemd.services = lib.listToAttrs (
              map (
                u:
                lib.nameValuePair "home-manager-${utils.escapeSystemdPath u}" {
                  serviceConfig.ExecStartPre = [
                    "${pkgs.coreutils}/bin/mkdir -p ${config.users.users.${u}.home}/.local/state/nix/profiles ${config.users.users.${u}.home}/.local/state/home-manager/gcroots"
                  ];
                }
              ) hmUsers
            );
          }
        )
      ];

      hostGpucc =
        if
          useGpuccKernel
          && gpuccSrc != null
          && builtins.pathExists (gpuccSrc + "/default.nix")
        then
          mkGpuccFor system gpuccSrc gpuccArch
        else
          null;
      hostUseGpucc = useGpuccKernel && hostGpucc != null;
      hostOverlay = mkOverlayWith {
        inherit system;
        useGpuccKernel = hostUseGpucc;
        gpucc = hostGpucc;
      };
      cpuOverlay = mkOverlayFor system;

      mkSystem =
        overlay: modules:
        lib.nixosSystem {
          specialArgs = { inherit ringoInstall; };
          modules = [
            {
              nixpkgs.hostPlatform = system;
              nixpkgs.config = mkPkgsConfig;
              nixpkgs.overlays = lib.mkBefore [ overlay ];
            }
          ] ++ commonModules ++ modules;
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

      standardConfig = mkSystem hostOverlay (hostOverridesModules ++ extraModules);
      spConfig = mkSystem hostOverlay ([ ../profiles/ringo-sp.nix ] ++ hostOverridesModules ++ extraModules);
      standardPureConfig = mkSystem cpuOverlay [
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

in
{
  inherit
    mkGpuccFor
    mkHost
    mkKernelPkgs
    mkOverlayFor
    mkOverlayWith
    mkPkgsConfig
    mkStandalonePkgs
    mkStandalonePkgsWith
    ;
  kernelPkgs = mkKernelPkgs "x86_64-linux";
  mkOverlay = mkOverlayFor "x86_64-linux";
}
