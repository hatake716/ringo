# Native Rust MCP server for NixOS, Home Manager, nix-darwin, Nixvim, NVF, Flakes, and NixHub.
# Built once inside the `strata-rs` workspace derivation to avoid duplicate Cargo compilation.
{
  lib,
  pkgs,
  stdenvNoCC,
  localPackages,
  ...
}:

stdenvNoCC.mkDerivation {
  pname = "mcp-nixos-rs";
  version = "3.0.2";
  dontUnpack = true;
  dontBuild = true;

  installPhase = ''
    runHook preInstall
    mkdir -p "$out/bin"
    ln -s "${localPackages.strata-rs.crates.mcp-nixos}/bin/mcp-nixos" "$out/bin/mcp-nixos"
    runHook postInstall
  '';

  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    test -x "$out/bin/mcp-nixos"
    if ${pkgs.glibc.bin}/bin/ldd "$out/bin/mcp-nixos" | grep -qE 'libgtk-4|libpython'; then
      echo "mcp-nixos must not link libgtk-4 or libpython" >&2
      exit 1
    fi
    "$out/bin/mcp-nixos" --version | grep -q "mcp-nixos 3.0.2"
    printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}' \
      | "$out/bin/mcp-nixos" | grep -q '"name":"mcp-nixos"'
    runHook postInstallCheck
  '';

  passthru = {
    tests = localPackages.strata-rs.crates.mcp-nixos.tests or { };
  };

  meta = {
    description = "Native Rust Model Context Protocol server for NixOS ecosystem queries";
    license = lib.licenses.mit;
    platforms = [ "x86_64-linux" ];
    mainProgram = "mcp-nixos";
  };
}
