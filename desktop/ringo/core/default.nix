# desktop/ringo/core/default.nix — Ringo session & greeter wiring.
#
# Tracks upstream nixpkgs directly (GNOME 51 freeze / vendored core/pkgs and
# gnome-software overlay removed; replaced by native Rust ringo-software-rs).

{ ... }:

{
  disabledModules = [
    "services/desktop-managers/gnome.nix"
  ];

  imports = [
    ./modules/tuigreet.nix
    ./modules/ringo-session.nix
    ./modules/greeter-units.nix
  ];
}
