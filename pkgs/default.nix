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
  useGpuccKernel ? false,
  gpucc ? null,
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
  useGpucc = useGpuccKernel && gpucc != null;
  linuxRingoCpuDrv = effectiveKernelPkgs.callPackage ./linux-ringo.nix {
    stdenv = effectiveKernelPkgs.stdenv;
  };
  linuxRingoGpuccDrv = effectiveKernelPkgs.callPackage ./linux-ringo.nix {
    stdenv = effectiveKernelPkgs.stdenv;
    useGpucc = true;
    inherit gpucc;
  };
  linuxRingoDrv = if useGpucc then linuxRingoGpuccDrv else linuxRingoCpuDrv;
  linuxRingoDevDrv = effectiveKernelPkgs.callPackage ./linux-ringo.nix (
    {
      stdenv = effectiveKernelPkgs.stdenv;
      fastDevBuild = true;
    }
    // pkgs.lib.optionalAttrs useGpucc {
      useGpucc = true;
      inherit gpucc;
    }
  );
  mkLinuxPackages = isGpucc: drv:
    let
      base = effectiveKernelPkgs.linuxPackagesFor drv;
    in
    if isGpucc then
      base.extend (_: lpPrev: {
        v4l2loopback = lpPrev.v4l2loopback.overrideAttrs (old: {
          # Keep `gpucc` out of nativeBuildInputs so its freestanding `$out/include` does not
          # shadow glibc headers during host/utils compilation (`--gpucc-dir` references `${gpucc}/bin`).
          nativeBuildInputs = (old.nativeBuildInputs or [ ]) ++ [
            effectiveKernelPkgs.python3
            effectiveKernelPkgs.kmod
          ];
          requiredSystemFeatures = (old.requiredSystemFeatures or [ ]) ++ [ "rocm-gpu" ];
          buildPhase = ''
            runHook preBuild
            python3 ${./linux-ringo/build-gpucc.py} --nix-extmod \
              --kdir "${drv.dev}/lib/modules/${drv.modDirVersion}/build" \
              --extmod-dir "$PWD" \
              --work-dir "$NIX_BUILD_TOP/gpucc-extmod-work" \
              --gpucc-dir "${gpucc}/bin" \
              --jobs "$NIX_BUILD_CORES" \
              -- "''${makeFlags[@]}"
            make utils
            runHook postBuild
          '';
          preInstall = (old.preInstall or "") + ''
            real_cc=""
            new_make_flags=()
            for flag in "''${makeFlags[@]}"; do
              case "$flag" in
                CC=*) real_cc="''${flag#CC=}" ;;
                *) new_make_flags+=("$flag") ;;
              esac
            done
            if [ -n "$real_cc" ]; then
              export GPUCC_REAL_CC="$real_cc"
            else
              export GPUCC_REAL_CC="$(command -v gcc || command -v cc)"
            fi
            export GPUCC_NIX_MODE=1
            export GPUCC_EMPTY_STUB_O="$NIX_BUILD_TOP/gpucc-extmod-work/empty_stub.o"
            export GPUCC_MANIFEST_PATH="$NIX_BUILD_TOP/gpucc-extmod-work/install_manifest.jsonl"
            export GPUCC_CAPTURE_BASE="$PWD"
            export GPUCC_SRCTREE="${drv.dev}/lib/modules/${drv.modDirVersion}/source"
            export GPUCC_LINK_MODE=1
            new_make_flags+=("CC=$NIX_BUILD_TOP/gpucc-extmod-work/capture_cc.sh")
            makeFlags=("''${new_make_flags[@]}")
          '';
        });
      })
    else
      base;
  linuxRingoCpu = linuxRingoCpuDrv // {
    passthru = (linuxRingoCpuDrv.passthru or { }) // {
      linuxPackages = mkLinuxPackages false linuxRingoCpuDrv;
      useGpucc = false;
    };
  };
  linuxRingo = linuxRingoDrv // {
    passthru = (linuxRingoDrv.passthru or { }) // {
      dev = linuxRingoDevDrv;
      linuxPackages = mkLinuxPackages useGpucc linuxRingoDrv;
      cpu = linuxRingoCpu;
      inherit useGpucc;
    } // pkgs.lib.optionalAttrs useGpucc {
      inherit gpucc;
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
