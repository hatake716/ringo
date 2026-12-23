{ lib, localPackages, stdenvNoCC }:
stdenvNoCC.mkDerivation {
  pname = "steam-dual-gpu-defaults";
  version = "2.0.0";
  dontUnpack = true;
  dontBuild = true;

  installPhase = ''
    mkdir -p $out/bin
    ln -s ${localPackages.services-rs}/bin/steam-dual-gpu-defaults $out/bin/steam-dual-gpu-defaults
    # NixOS owns identical units in modules/gaming.nix.
  '';

  meta = with lib; {
    description = "Set steam-dual-gpu as default LaunchOptions for all Steam games";
    license = licenses.mit;
    platforms = platforms.linux;
    mainProgram = "steam-dual-gpu-defaults";
  };
}
