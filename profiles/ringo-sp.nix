{ lib, ... }:
{
  # Beat configuration.nix's mkDefault (1000) while still letting
  # sp-mode-overrides.json (mkOverride 900) override it cleanly.
  ringo.spMode.enable = lib.mkOverride 950 true;
}
