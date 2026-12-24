# 独自パッケージの共通入口。通常のレシピはここへ列挙せず、直下の *.nix
# から発見する。必須引数を持つ builder / overlay の例外は更新ツールと共有する。
# localPackages を callPackage のスコープへ展開しないこと:
# qtscrcpy 等の上流属性と衝突させないため。
{ pkgs, extraPackages ? { } }:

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

  callRecipe = pkgs.lib.callPackageWith (pkgs // { rustPlatform = fastRustPlatform; });
in
pkgs.lib.mapAttrs'
  (file: _: pkgs.lib.nameValuePair
    (pkgs.lib.removeSuffix ".nix" file)
    (callRecipe (./. + "/${file}") { }))
  recipes
// extraPackages
