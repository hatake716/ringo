{
  pkgs,
  crane ? null,
  rustPlatform,
}:

let
  defaultFastRustEnv = {
    CARGO_BUILD_RUSTFLAGS = "-C debuginfo=0";
    CARGO_PROFILE_RELEASE_LTO = "false";
    CARGO_PROFILE_RELEASE_CODEGEN_UNITS = "16";
    CARGO_PROFILE_RELEASE_STRIP = "symbols";
  };

  hasCrane = crane != null;

  craneLib =
    if hasCrane then
      (crane.mkLib pkgs).overrideScope (
        _final: _prev: {
          stdenvSelector = p: p.stdenvAdapters.useMoldLinker p.stdenv;
        }
      )
    else
      null;

  # ワークスペースの一部のメンバーだけを実ファイルで上書きし、残りのメンバーは
  # mkDummySrc のスタブを維持する（他アプリ変更による巻き込み再ビルドを遮断する）。
  mkMemberSrc =
    {
      dummySrc,
      realSrc,
      overlaySubdirs,
      extraCommands ? "",
    }:
    let
      copyCmds = pkgs.lib.concatMapStringsSep "\n" (sub: ''
        if [ -e "${realSrc}/${sub}" ]; then
          mkdir -p "$out/$(dirname "${sub}")"
          rm -rf "$out/${sub}"
          cp -r --no-preserve=mode,ownership "${realSrc}/${sub}" "$out/${sub}"
          chmod -R u+w "$out/${sub}"
        fi
      '') overlaySubdirs;
    in
    pkgs.runCommandLocal "source" { } ''
      cp -r --no-preserve=mode,ownership "${dummySrc}" "$out"
      chmod -R u+w "$out"
      ${copyCmds}
      ${extraCommands}
    '';

  mkFastDeps =
    {
      pname,
      version ? "0.1.0",
      depsSrc,
      cargoLock,
      sourceRoot ? null,
      cargoExtraArgs ? "--locked",
      nativeBuildInputs ? [ ],
      buildInputs ? [ ],
      env ? { },
      postPatch ? "",
      extraDummyScript ? "",
      installCargoArtifactsMode ? "use-symlink",
    }:
    let
      dummySrc = craneLib.mkDummySrc {
        src = depsSrc;
        inherit cargoLock extraDummyScript;
      };
      cargoVendorDir = craneLib.vendorCargoDeps {
        inherit cargoLock;
      };
      cargoTomlContents = ''
        [package]
        name = "${pname}"
        version = "${version}"
      '';
    in
    craneLib.buildDepsOnly (
      {
        inherit
          pname
          version
          dummySrc
          cargoTomlContents
          cargoLock
          cargoVendorDir
          cargoExtraArgs
          nativeBuildInputs
          buildInputs
          postPatch
          installCargoArtifactsMode
          ;
        doCheck = false;
        env = defaultFastRustEnv // env;
      }
      // pkgs.lib.optionalAttrs (sourceRoot != null) { inherit sourceRoot; }
    );

  mkFastPackage =
    {
      pname,
      version ? "0.1.0",
      src,
      depsSrc ? null,
      cargoLock,
      cargoArtifacts ? null,
      sourceRoot ? null,
      cargoExtraArgs ? "--locked",
      cargoTestExtraArgs ? cargoExtraArgs,
      nativeBuildInputs ? [ ],
      buildInputs ? [ ],
      nativeCheckInputs ? [ ],
      env ? { },
      postPatch ? "",
      preFixup ? "",
      postInstall ? "",
      postFixup ? "",
      doCheckOverride ? false,
      doInstallCheck ? false,
      nativeInstallCheckInputs ? [ ],
      installCheckPhase ? "",
      installCargoArtifactsMode ? "use-symlink",
      passthru ? { },
      meta ? { },
    }:
    if !hasCrane then
      let
        toFlags =
          s: pkgs.lib.filter (tok: tok != "" && tok != "--locked") (pkgs.lib.splitString " " s);
        cargoBuildFlags = toFlags cargoExtraArgs;
        cargoTestFlags = toFlags cargoTestExtraArgs;
      in
      rustPlatform.buildRustPackage (
        {
          inherit
            pname
            version
            src
            nativeBuildInputs
            buildInputs
            nativeCheckInputs
            cargoBuildFlags
            cargoTestFlags
            postPatch
            preFixup
            postInstall
            postFixup
            doInstallCheck
            nativeInstallCheckInputs
            meta
            ;
          cargoLock = {
            lockFile = cargoLock;
          };
          env = defaultFastRustEnv // env;
          doCheck = doCheckOverride;
          passthru = passthru // {
            tests = (passthru.tests or { }) // {
              unit = rustPlatform.buildRustPackage (
                {
                  inherit
                    pname
                    version
                    src
                    nativeBuildInputs
                    buildInputs
                    nativeCheckInputs
                    cargoBuildFlags
                    cargoTestFlags
                    postPatch
                    meta
                    ;
                  cargoLock = {
                    lockFile = cargoLock;
                  };
                  env = defaultFastRustEnv // env;
                  doCheck = true;
                  doInstallCheck = false;
                }
                // pkgs.lib.optionalAttrs (sourceRoot != null) { inherit sourceRoot; }
              );
            };
          };
        }
        // pkgs.lib.optionalAttrs (sourceRoot != null) { inherit sourceRoot; }
        // pkgs.lib.optionalAttrs (installCheckPhase != "") { inherit installCheckPhase; }
      )
    else
      let
        cargoVendorDir = craneLib.vendorCargoDeps {
          inherit cargoLock;
        };
        cargoTomlContents = ''
          [package]
          name = "${pname}"
          version = "${version}"
        '';
        resolvedArtifacts =
          if cargoArtifacts != null then
            cargoArtifacts
          else if depsSrc != null then
            mkFastDeps {
              inherit
                pname
                version
                depsSrc
                cargoLock
                sourceRoot
                cargoExtraArgs
                nativeBuildInputs
                buildInputs
                env
                postPatch
                installCargoArtifactsMode
                ;
            }
          else
            craneLib.buildDepsOnly (
              {
                inherit
                  pname
                  version
                  src
                  cargoTomlContents
                  cargoLock
                  cargoVendorDir
                  cargoExtraArgs
                  nativeBuildInputs
                  buildInputs
                  postPatch
                  installCargoArtifactsMode
                  ;
                doCheck = false;
                env = defaultFastRustEnv // env;
              }
              // pkgs.lib.optionalAttrs (sourceRoot != null) { inherit sourceRoot; }
            );

        unitTestDrv = craneLib.cargoTest (
          {
            inherit
              pname
              version
              src
              cargoTomlContents
              cargoLock
              cargoVendorDir
              buildInputs
              nativeCheckInputs
              postPatch
              meta
              ;
            nativeBuildInputs = [ pkgs.rsync ] ++ nativeBuildInputs;
            cargoArtifacts = resolvedArtifacts;
            cargoExtraArgs = cargoTestExtraArgs;
            env = defaultFastRustEnv // env;
          }
          // pkgs.lib.optionalAttrs (sourceRoot != null) { inherit sourceRoot; }
        );
      in
      craneLib.buildPackage (
        {
          inherit
            pname
            version
            src
            cargoTomlContents
            cargoLock
            cargoVendorDir
            cargoExtraArgs
            buildInputs
            postPatch
            preFixup
            postInstall
            postFixup
            doInstallCheck
            nativeInstallCheckInputs
            meta
            ;
          nativeBuildInputs = [ pkgs.rsync ] ++ nativeBuildInputs;
          cargoArtifacts = resolvedArtifacts;
          doCheck = doCheckOverride;
          env = defaultFastRustEnv // env;
          passthru = passthru // {
            cargoDepsArtifacts = resolvedArtifacts;
            tests = (passthru.tests or { }) // {
              unit = unitTestDrv;
            };
          };
        }
        // pkgs.lib.optionalAttrs (sourceRoot != null) { inherit sourceRoot; }
        // pkgs.lib.optionalAttrs (installCheckPhase != "") { inherit installCheckPhase; }
      );
in
{
  inherit
    hasCrane
    craneLib
    defaultFastRustEnv
    mkMemberSrc
    mkFastDeps
    mkFastPackage
    ;
}
