# Native Rust CLI and MCP host agent binaries for Strata (`apps/strata-rs`).
#
# 3 クレート (`strata-cli`, `strata-agent`, `mcp-nixos`) を共有 cargoArtifacts 上で
# 個別 derivation (`passthru.crates.<name>`) としてビルドし、相互の巻き込み再ビルドを防ぐ。
{
  lib,
  pkgs,
  fastCrane,
  ...
}:

let
  srcDir = ../apps/strata-rs;
  cargoLock = ../apps/strata-rs/Cargo.lock;
  depsSrc = lib.cleanSourceWith {
    src = srcDir;
    name = "source";
    filter = path: type:
      builtins.baseNameOf path != "target" && lib.cleanSourceFilter path type;
  };
  fullSrc = lib.fileset.toSource {
    root = srcDir;
    fileset = lib.fileset.difference srcDir (lib.fileset.maybeMissing (srcDir + "/target"));
  };

  strataDummySrc =
    if fastCrane.hasCrane then
      fastCrane.craneLib.mkDummySrc {
        src = depsSrc;
        inherit cargoLock;
      }
    else
      null;

  strataArtifacts =
    if fastCrane.hasCrane then
      fastCrane.craneLib.buildDepsOnly {
        pname = "strata-rs-deps";
        version = "0.2.47";
        dummySrc = strataDummySrc;
        cargoTomlContents = ''
          [package]
          name = "strata-rs-deps"
          version = "0.2.47"
        '';
        inherit cargoLock;
        cargoVendorDir = fastCrane.craneLib.vendorCargoDeps {
          inherit cargoLock;
        };
        cargoExtraArgs = "--locked --workspace";
        doCheck = false;
        installCargoArtifactsMode = "use-symlink";
        env = fastCrane.defaultFastRustEnv;
      }
    else
      null;

  fullFallback =
    if !fastCrane.hasCrane then
      fastCrane.mkFastPackage {
        pname = "strata-rs";
        version = "0.2.47";
        inherit depsSrc cargoLock;
        src = fullSrc;
        cargoExtraArgs = "--locked -p strata-cli -p strata-agent -p mcp-nixos";
        cargoTestExtraArgs = "--locked -p strata-cli -p strata-agent -p mcp-nixos";
        doInstallCheck = true;
        installCheckPhase = ''
          runHook preInstallCheck
          for bin in \
            strata strata-runtime strata-server strata-setup strata-release-for-win11 \
            opencode-render-config strata-check opencode-askpass \
            strata-agent-mcp strata-agent-workspace strata-agent-askpass mcp-nixos
          do
            test -x "$out/bin/$bin"
            if ldd "$out/bin/$bin" | grep -qE 'libgtk-4|libpython'; then
              echo "$bin must not link libgtk-4 or libpython" >&2
              exit 1
            fi
          done
          "$out/bin/strata" --help >/dev/null
          "$out/bin/opencode-render-config" --help >/dev/null
          "$out/bin/strata-check" --help >/dev/null
          runHook postInstallCheck
        '';
      }
    else
      null;

  mkCrateDrv =
    {
      crate,
      bins,
      extraCheck ? "",
    }:
    if fastCrane.hasCrane then
      fastCrane.mkFastPackage {
        pname = "strata-rs-${crate}";
        version = "0.2.47";
        src = fastCrane.mkMemberSrc {
          dummySrc = strataDummySrc;
          realSrc = lib.fileset.toSource {
            root = srcDir;
            fileset = lib.fileset.difference
              (lib.fileset.unions [
                ../apps/strata-rs/Cargo.toml
                (../apps/strata-rs/crates + "/${crate}")
              ])
              (lib.fileset.maybeMissing (srcDir + "/target"));
          };
          overlaySubdirs = [
            "Cargo.toml"
            "crates/${crate}"
          ];
        };
        cargoArtifacts = strataArtifacts;
        inherit cargoLock;
        cargoExtraArgs = "--locked -p ${crate}";
        cargoTestExtraArgs = "--locked -p ${crate}";
        doInstallCheck = true;
        installCheckPhase = ''
          runHook preInstallCheck
          for bin in ${lib.concatStringsSep " " bins}; do
            test -x "$out/bin/$bin"
            if ldd "$out/bin/$bin" | grep -qE 'libgtk-4|libpython'; then
              echo "$bin must not link libgtk-4 or libpython" >&2
              exit 1
            fi
          done
          ${extraCheck}
          runHook postInstallCheck
        '';
      }
    else
      fullFallback;

  crates = {
    strata-cli = mkCrateDrv {
      crate = "strata-cli";
      bins = [
        "strata"
        "strata-runtime"
        "strata-server"
        "strata-setup"
        "strata-release-for-win11"
        "opencode-render-config"
        "strata-check"
        "opencode-askpass"
      ];
      extraCheck = ''
        "$out/bin/strata" --help >/dev/null
        "$out/bin/opencode-render-config" --help >/dev/null
        "$out/bin/strata-check" --help >/dev/null
      '';
    };
    strata-agent = mkCrateDrv {
      crate = "strata-agent";
      bins = [
        "strata-agent-mcp"
        "strata-agent-workspace"
        "strata-agent-askpass"
      ];
    };
    mcp-nixos = mkCrateDrv {
      crate = "mcp-nixos";
      bins = [ "mcp-nixos" ];
    };
  };

  allUnitTestDrv =
    if fastCrane.hasCrane then
      pkgs.runCommand "strata-rs-unit-all" { } ''
        ${lib.concatMapStringsSep "\n" (drv: ''test -e "${drv.tests.unit}"'') (builtins.attrValues crates)}
        touch "$out"
      ''
    else
      fullFallback.tests.unit;
in
if fastCrane.hasCrane then
  pkgs.symlinkJoin {
    name = "strata-rs-0.2.47";
    paths = builtins.attrValues crates;
    passthru = {
      inherit crates;
      cargoDepsArtifacts = strataArtifacts;
      tests = {
        unit = allUnitTestDrv;
      } // lib.mapAttrs' (name: drv: lib.nameValuePair "unit-${name}" drv.tests.unit) crates;
    };
    meta = {
      description = "Native Rust Strata CLI, OpenCode tools, and host workspace MCP agent";
      license = lib.licenses.mit;
      platforms = [ "x86_64-linux" ];
      mainProgram = "strata";
    };
  }
else
  fullFallback // {
    passthru = (fullFallback.passthru or { }) // {
      inherit crates;
    };
  }
