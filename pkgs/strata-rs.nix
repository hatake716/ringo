# Native Rust CLI and MCP host agent binaries for Strata (`apps/strata-rs`).
{
  lib,
  fastCrane,
  ...
}:

let
  srcDir = ../apps/strata-rs;
  pkgFlags = "--locked -p strata-cli -p strata-agent -p mcp-nixos";
in
fastCrane.mkFastPackage {
  pname = "strata-rs";
  version = "0.2.37";

  depsSrc = lib.cleanSourceWith {
    src = srcDir;
    name = "source";
    filter = path: type:
      builtins.baseNameOf path != "target" && lib.cleanSourceFilter path type;
  };
  src = lib.fileset.toSource {
    root = srcDir;
    fileset = lib.fileset.difference srcDir (lib.fileset.maybeMissing (srcDir + "/target"));
  };

  cargoLock = ../apps/strata-rs/Cargo.lock;

  cargoExtraArgs = pkgFlags;
  cargoTestExtraArgs = pkgFlags;

  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    for bin in \
      strata \
      strata-runtime \
      strata-server \
      strata-setup \
      strata-release-for-win11 \
      opencode-render-config \
      strata-check \
      opencode-askpass \
      strata-agent-mcp \
      strata-agent-workspace \
      strata-agent-askpass \
      mcp-nixos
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

  meta = {
    description = "Native Rust Strata CLI, OpenCode tools, and host workspace MCP agent";
    license = lib.licenses.mit;
    platforms = [ "x86_64-linux" ];
    mainProgram = "strata";
  };
}
