# Native Rust CLI and MCP host agent binaries for Strata (`apps/strata-rs`).
{
  lib,
  rustPlatform,
  ...
}:

rustPlatform.buildRustPackage {
  pname = "strata-rs";
  version = "0.2.37";

  src = lib.cleanSourceWith {
    src = ../apps/strata-rs;
    filter = path: type:
      let
        base = builtins.baseNameOf path;
      in
      base != "target" && lib.cleanSourceFilter path type;
  };

  cargoLock = {
    lockFile = ../apps/strata-rs/Cargo.lock;
  };

  cargoBuildFlags = [
    "-p"
    "strata-cli"
    "-p"
    "strata-agent"
  ];
  cargoTestFlags = [
    "-p"
    "strata-cli"
    "-p"
    "strata-agent"
  ];

  env.CARGO_BUILD_RUSTFLAGS = "-C debuginfo=0";

  doCheck = true;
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
      strata-agent-askpass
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
