{
  description = "Ringo OS — Pure Rust Wayland Desktop Environment, Custom Apps & NixOS Distribution";

  # ホストは nixos-unstable を基準とする。
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  # カーネル (linux-ringo) とカーネルモジュールは nixpkgs 更新時の不要な再ビルドを防ぐため独立入力に分離する。
  inputs.nixpkgs-kernel.url = "github:NixOS/nixpkgs/nixos-unstable";

  # ビルド依存キャッシュ (buildDepsOnly) 用の crane。
  inputs.crane.url = "github:ipetkov/crane";

  # ユーザー個人の環境 (ホームディレクトリ) を宣言的に管理する。
  # nixpkgs unstable と home-manager master のペアリングを維持する。
  inputs.home-manager = {
    url = "github:nix-community/home-manager/master";
    inputs.nixpkgs.follows = "nixpkgs";
  };

  # Flatpak アプリを宣言的に管理する。
  inputs.nix-flatpak.url = "github:gmodena/nix-flatpak";

  outputs = { self, nixpkgs, nixpkgs-kernel, home-manager, nix-flatpak, crane }:
    let
      lib = nixpkgs.lib;
      hostBuilder = import ./lib/mk-host.nix {
        inherit
          self
          nixpkgs
          nixpkgs-kernel
          crane
          home-manager
          nix-flatpak
          ;
      };

      devHost =
        if builtins.pathExists ./local-dev.nix then
          import ./local-dev.nix
        else
          { };

      hostOut = hostBuilder.mkHost ({ hostDir = ./.; } // devHost);
      spConfig = hostOut.nixosConfigurations.ringo-sp;
      standardPureConfig = hostOut.nixosConfigurations.ringo-8gb;
      kernelPkgs = hostBuilder.kernelPkgs;
      mkOverlay = hostBuilder.mkOverlay;
      ringoUiAssets = import ./desktop/ringo/ui/assets.nix { pkgs = standardPureConfig.pkgs; };
      ringoThemeAssets = import ./desktop/ringo/ui/theme-assets.nix { pkgs = standardPureConfig.pkgs; };

      ringo8gbInstalledUefiJp = hostBuilder.mkInstalledRef {
        overrides = {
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
      };

      ringo8gbInstalledUefiDualBoot = hostBuilder.mkInstalledRef {
        overrides = {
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
      };

      ringo8gbInstalledBiosUs = hostBuilder.mkInstalledRef {
        overrides = {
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
      };

      # Ringo OS インストールメディア (16 GB USB 対応・対話型ターミナルインストーラー ISO)。
      installerConfig = lib.nixosSystem {
        specialArgs = {
          inherit
            nixpkgs
            nixpkgs-kernel
            crane
            home-manager
            nix-flatpak
            ringo8gbInstalledUefiJp
            ringo8gbInstalledUefiDualBoot
            ringo8gbInstalledBiosUs
            ;
          ringo8gbSystem = standardPureConfig;
          spPkgs = spConfig.pkgs;
        };
        modules = [
          {
            nixpkgs.hostPlatform = "x86_64-linux";
            nixpkgs.config = hostBuilder.mkPkgsConfig;
            nixpkgs.overlays = lib.mkBefore [ mkOverlay ];
          }
          ./installer/iso.nix
        ];
      };
    in
    {
      lib = {
        inherit (hostBuilder) mkHost;
      };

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

      # ホストの最終 pkgs を使い、個別ビルドもシステムと同じ overlay / runtime にする。
      packages.x86_64-linux = spConfig.pkgs.localPackages // {
        installer-iso = installerConfig.config.system.build.isoImage;
      };

      legacyPackages.x86_64-linux.cacheExtras = {
        gnustep-base = standardPureConfig.pkgs.gnustep-base;
        unar = standardPureConfig.pkgs.unar;
        python3-hid-parser = standardPureConfig.pkgs.python3Packages.hid-parser;
        solaar = standardPureConfig.pkgs.solaar;
        python314-doc = standardPureConfig.pkgs.python314.doc;
        whitesur-icon-theme = standardPureConfig.pkgs.whitesur-icon-theme;
        librepods = standardPureConfig.pkgs.librepods;
        opencode = spConfig.pkgs.opencode;
        opencode-desktop = spConfig.pkgs.opencode-desktop;
        ringo-desktop-artwork = ringoUiAssets.artwork;
        ringo-base-themes = ringoUiAssets.themes;
        ringo-default-wallpapers = ringoUiAssets.wallpapers;
        ringo-accent-assets = ringoThemeAssets.accentAssets;
        ringo-gtk-themes = ringoThemeAssets.ringoGtkThemes;
      };

      checks.x86_64-linux = import ./pkgs/lib/checks.nix {
        pkgs = spConfig.pkgs;
        inherit (hostBuilder) mkHost;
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
            localPackages.rnix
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

      nixosConfigurations = hostOut.nixosConfigurations // {
        ringo-installer = installerConfig;
      };
    };
}
