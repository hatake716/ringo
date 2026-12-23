# Native Rust MCP server for NixOS, Home Manager, nix-darwin, Nixvim, NVF, Flakes, and NixHub.
{
  lib,
  rustPlatform,
  ...
}:

rustPlatform.buildRustPackage {
  pname = "mcp-nixos-rs";
  version = "3.0.2";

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
    "mcp-nixos"
  ];
  cargoTestFlags = [
    "-p"
    "mcp-nixos"
  ];

  env.CARGO_BUILD_RUSTFLAGS = "-C debuginfo=0";

  doCheck = true;
  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    test -x "$out/bin/mcp-nixos"
    if ldd "$out/bin/mcp-nixos" | grep -qE 'libgtk-4|libpython'; then
      echo "mcp-nixos must not link libgtk-4 or libpython" >&2
      exit 1
    fi
    "$out/bin/mcp-nixos" --version | grep -q "mcp-nixos 3.0.2"
    printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}' \
      | "$out/bin/mcp-nixos" | grep -q '"name":"mcp-nixos"'
    runHook postInstallCheck
  '';

  meta = {
    description = "Native Rust Model Context Protocol server for NixOS ecosystem queries";
    license = lib.licenses.mit;
    platforms = [ "x86_64-linux" ];
    mainProgram = "mcp-nixos";
  };
}
