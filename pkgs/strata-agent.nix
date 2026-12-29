# Host filesystem/command tools for Strata's agent runtime (Rust).
{ pkgs, lib, localPackages ? pkgs.localPackages, ... }:

let
  toolPath = lib.makeBinPath (with pkgs; [
    bash coreutils findutils gnugrep gnused ripgrep git python3 nodejs
  ]);
in
pkgs.runCommand "strata-agent" {
  nativeBuildInputs = [ pkgs.makeWrapper ];
  meta = {
    description = "Native Rust host filesystem, network and command access for the Strata agent";
    platforms = [ "x86_64-linux" ];
    mainProgram = "strata-agent-mcp";
  };
} ''
  mkdir -p "$out/bin"
  makeWrapper ${localPackages.strata-rs.crates.strata-agent}/bin/strata-agent-askpass "$out/bin/strata-agent-askpass" \
    --set-default STRATA_ZENITY_BIN "${pkgs.zenity}/bin/zenity"
  makeWrapper ${localPackages.strata-rs.crates.strata-agent}/bin/strata-agent-mcp "$out/bin/strata-agent-mcp" \
    --set STRATA_TOOL_PATH "${toolPath}" \
    --set STRATA_AGENT_BASH "${pkgs.bash}/bin/bash" \
    --set STRATA_AGENT_RG "${pkgs.ripgrep}/bin/rg" \
    --set STRATA_ASKPASS_BIN "$out/bin/strata-agent-askpass"
  makeWrapper ${localPackages.strata-rs.crates.strata-agent}/bin/strata-agent-workspace "$out/bin/strata-agent-workspace" \
    --set STRATA_TOOL_PATH "${toolPath}" \
    --set STRATA_AGENT_BASH "${pkgs.bash}/bin/bash" \
    --set STRATA_AGENT_RG "${pkgs.ripgrep}/bin/rg" \
    --set STRATA_ASKPASS_BIN "$out/bin/strata-agent-askpass"
''
