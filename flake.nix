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

      devUseGpucc = devHost.useGpuccKernel or false;
      localGpuccPkg =
        if
          devUseGpucc
          && (devHost.gpuccSrc or null) != null
          && builtins.pathExists (devHost.gpuccSrc + "/default.nix")
        then
          hostBuilder.mkGpuccFor "x86_64-linux" devHost.gpuccSrc (devHost.gpuccArch or "gfx1101")
        else
          null;

      hostOut = hostBuilder.mkHost ({ hostDir = ./.; } // devHost);
      standalonePkgs = hostBuilder.mkStandalonePkgsWith {
        system = "x86_64-linux";
        useGpuccKernel = devUseGpucc && localGpuccPkg != null;
        gpucc = localGpuccPkg;
      };
      cpuStandalonePkgs = hostBuilder.mkStandalonePkgs "x86_64-linux";
      kernelPkgs = hostBuilder.kernelPkgs;
      mkOverlay = hostBuilder.mkOverlay;
      ringoUiAssets = import ./desktop/ringo/ui/assets.nix { pkgs = standalonePkgs; };
      ringoThemeAssets = import ./desktop/ringo/ui/theme-assets.nix { pkgs = standalonePkgs; };

      # Ringo OS ネットワークインストールメディア (< 1.5 GB・ハイブリッド UEFI/BIOS 対話型インストーラー ISO)。
      installerConfig = lib.nixosSystem {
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

      # フル NixOS モジュール評価を回避した standalonePkgs を使い、個別ビルド・評価を高速化する。
      # overlays と config はホスト構成と同一のため drvPath は一致する。
      packages.x86_64-linux = standalonePkgs.localPackages // {
        installer-iso = installerConfig.config.system.build.isoImage;
      } // lib.optionalAttrs (localGpuccPkg != null) {
        gpucc = localGpuccPkg;
      };

      legacyPackages.x86_64-linux = {
        linux-ringo-dev = standalonePkgs.localPackages.linux-ringo.passthru.dev;
        linux-ringo-cpu = cpuStandalonePkgs.localPackages.linux-ringo;
        v4l2loopback-ringo-cpu = cpuStandalonePkgs.localPackages.v4l2loopback-ringo;
        cacheExtras = {
          gnustep-base = standalonePkgs.gnustep-base;
          unar = standalonePkgs.unar;
          python3-hid-parser = standalonePkgs.python3Packages.hid-parser;
          solaar = standalonePkgs.solaar;
          python314-doc = standalonePkgs.python314.doc;
          whitesur-icon-theme = standalonePkgs.whitesur-icon-theme;
          librepods = standalonePkgs.librepods;
          opencode = standalonePkgs.opencode;
          opencode-desktop = standalonePkgs.opencode-desktop;
          ringo-desktop-artwork = ringoUiAssets.artwork;
          ringo-base-themes = ringoUiAssets.themes;
          ringo-default-wallpapers = ringoUiAssets.wallpapers;
          ringo-accent-assets = ringoThemeAssets.accentAssets;
          ringo-gtk-themes = ringoThemeAssets.ringoGtkThemes;
        };
      };

      checks.x86_64-linux = import ./pkgs/lib/checks.nix {
        pkgs = standalonePkgs;
        inherit (hostBuilder) mkHost;
      };

      devShells.x86_64-linux = {
        default = standalonePkgs.mkShell {
          packages = with standalonePkgs; [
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
            export RUSTC_WRAPPER="${standalonePkgs.sccache}/bin/sccache"
          '';
        };
        kernel = kernelPkgs.mkShell {
          nativeBuildInputs = [
            kernelPkgs.gnumake
            kernelPkgs.gcc
            kernelPkgs.binutils
            kernelPkgs.bison
            kernelPkgs.flex
            kernelPkgs.perl
            kernelPkgs.bc
            kernelPkgs.openssl.dev
            kernelPkgs.elfutils.dev
            kernelPkgs.zlib.dev
            kernelPkgs.gmp.dev
            kernelPkgs.mpfr.dev
            kernelPkgs.libmpc
            kernelPkgs.python3
            kernelPkgs.lz4
            kernelPkgs.pkg-config
            kernelPkgs.rsync
            kernelPkgs.util-linux
            kernelPkgs.ccache
            kernelPkgs.kmod
            kernelPkgs.zstd
            kernelPkgs.pahole
            kernelPkgs.gnupatch
            kernelPkgs.gnutar
            kernelPkgs.gzip
            kernelPkgs.cpio
            kernelPkgs.e2fsprogs
            kernelPkgs.qemu_kvm
          ] ++ lib.optional (localGpuccPkg != null) localGpuccPkg;
          buildInputs = [
            kernelPkgs.openssl
            kernelPkgs.elfutils
            kernelPkgs.zlib
            kernelPkgs.gmp
            kernelPkgs.mpfr
            kernelPkgs.libmpc
          ];
          RINGO_BUSYBOX_BIN = "${kernelPkgs.busybox}/bin/busybox";
          PKG_CONFIG_PATH = "${kernelPkgs.openssl.dev}/lib/pkgconfig:${kernelPkgs.elfutils.dev}/lib/pkgconfig:${kernelPkgs.zlib.dev}/lib/pkgconfig";
          CPATH = "${kernelPkgs.openssl.dev}/include:${kernelPkgs.elfutils.dev}/include:${kernelPkgs.zlib.dev}/include:${kernelPkgs.gmp.dev}/include:${kernelPkgs.mpfr.dev}/include:${kernelPkgs.libmpc}/include";
          LIBRARY_PATH = "${kernelPkgs.openssl.out}/lib:${kernelPkgs.elfutils.out}/lib:${kernelPkgs.zlib.out}/lib:${kernelPkgs.gmp.out}/lib:${kernelPkgs.mpfr.out}/lib:${kernelPkgs.libmpc}/lib";
          NIX_LDFLAGS = "-rpath ${kernelPkgs.openssl.out}/lib -rpath ${kernelPkgs.elfutils.out}/lib -rpath ${kernelPkgs.zlib.out}/lib -L${kernelPkgs.openssl.out}/lib -L${kernelPkgs.elfutils.out}/lib -L${kernelPkgs.zlib.out}/lib";
          shellHook = ''
            export RINGO_BUSYBOX_BIN="${kernelPkgs.busybox}/bin/busybox"
            ${lib.optionalString (localGpuccPkg != null) ''export RINGO_GPUCC_DIR="${localGpuccPkg}/bin"''}
            export CCACHE_DIR="''${XDG_CACHE_HOME:-$HOME/.cache}/ringo/kernel-ccache"
            mkdir -p "$CCACHE_DIR"
            ringo-kernel-dev-make() {
              make -j"$(nproc)" CC="ccache gcc" HOSTCC="ccache gcc" "$@"
            }
            export -f ringo-kernel-dev-make
          '';
        };
      };

      nixosConfigurations = hostOut.nixosConfigurations // {
        ringo-installer = installerConfig;
      };
    };
}
