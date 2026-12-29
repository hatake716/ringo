# 独自パッケージの共通入口。通常のレシピはここへ列挙せず、直下の *.nix
# から発見する。必須引数を持つ builder / overlay の例外は更新ツールと共有する。
# localPackages を callPackage のスコープへ展開しないこと:
# qtscrcpy 等の上流属性と衝突させないため。
{
  pkgs,
  upstreamPkgs ? pkgs,
  extraPackages ? { },
  crane ? null,
  kernelPkgs ? null,
}:

let
  policy = builtins.fromJSON (builtins.readFile ./update-config.json);
  recipes = pkgs.lib.filterAttrs
    (name: type: type == "regular" && pkgs.lib.hasSuffix ".nix" name
      && !(builtins.hasAttr name policy.excludedRecipes))
    (builtins.readDir ./.);

  fastRustStdenv = pkgs.stdenvAdapters.useMoldLinker pkgs.stdenv;
  baseFastRustPlatform = pkgs.makeRustPlatform {
    cargo = pkgs.cargo;
    rustc = pkgs.rustc;
    stdenv = fastRustStdenv;
  };
  defaultFastRustEnv = {
    CARGO_BUILD_RUSTFLAGS = "-C debuginfo=0";
    CARGO_PROFILE_RELEASE_LTO = "false";
    CARGO_PROFILE_RELEASE_CODEGEN_UNITS = "16";
    CARGO_PROFILE_RELEASE_STRIP = "symbols";
  };
  fastRustPlatform = baseFastRustPlatform // {
    buildRustPackage = args:
      let
        mkAttrs = isUnit: finalAttrs:
          let
            resolved = if builtins.isFunction args then args finalAttrs else args;
            baseEnv = defaultFastRustEnv // (resolved.env or { });
            basePassthru = resolved.passthru or { };
            unitDrv = baseFastRustPlatform.buildRustPackage (mkAttrs true);
          in
          (removeAttrs resolved [ "doCheckOverride" ])
          // {
            env = baseEnv;
            doCheck = if isUnit then true else (resolved.doCheckOverride or false);
          }
          // pkgs.lib.optionalAttrs isUnit {
            doInstallCheck = false;
          }
          // pkgs.lib.optionalAttrs (!isUnit) {
            passthru = basePassthru // {
              tests = (basePassthru.tests or { }) // {
                unit = unitDrv;
              };
            };
          };
      in
      baseFastRustPlatform.buildRustPackage (mkAttrs false);
  };

  effectiveKernelPkgs = if kernelPkgs != null then kernelPkgs else pkgs;
  llvmKernelPackages = effectiveKernelPkgs.llvmPackages;
  llvmKernelStdenv = effectiveKernelPkgs.stdenvAdapters.overrideCC effectiveKernelPkgs.stdenv (
    effectiveKernelPkgs.wrapCCWith {
      cc = llvmKernelPackages.clang-unwrapped;
      bintools = llvmKernelPackages.bintools;
    }
  );
  linuxRingoDrv = effectiveKernelPkgs.callPackage ./linux-ringo.nix {
    stdenv = llvmKernelStdenv;
    llvmPackages = llvmKernelPackages;
  };
  linuxRingoDevDrv = effectiveKernelPkgs.callPackage ./linux-ringo.nix {
    stdenv = llvmKernelStdenv;
    llvmPackages = llvmKernelPackages;
    fastDevBuild = true;
  };
  linuxRingo = linuxRingoDrv // {
    passthru = (linuxRingoDrv.passthru or { }) // {
      dev = linuxRingoDevDrv;
      linuxPackages = effectiveKernelPkgs.linuxPackagesFor linuxRingoDrv;
    };
  };

  fastCrane = import ./lib/crane-helpers.nix {
    inherit pkgs crane;
    rustPlatform = fastRustPlatform;
  };
  gtkWorkspaces = import ./lib/gtk-workspaces.nix {
    inherit pkgs;
    inherit (pkgs) lib;
    inherit fastCrane;
    rustPlatform = fastRustPlatform;
  };

  callRecipe = pkgs.lib.callPackageWith (
    pkgs // {
      rustPlatform = fastRustPlatform;
      inherit upstreamPkgs crane fastCrane gtkWorkspaces;
    }
  );
in
pkgs.lib.mapAttrs'
  (file: _:
    let
      name = pkgs.lib.removeSuffix ".nix" file;
    in
    pkgs.lib.nameValuePair
      name
      (if file == "linux-ringo.nix" then linuxRingo else callRecipe (./. + "/${file}") { }))
  recipes
// extraPackages
