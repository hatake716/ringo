# Upstream Strata source for the Python server and local gfx1101 HIP build.
{ pkgs, ... }:
let
  version = "0.2.47";
in
pkgs.fetchFromGitHub {
  name = "strata-source-${version}";
  owner = "Niko1221";
  repo = "Strata";
  # Source commit recorded in the official v0.2.47 / Control 0.1.99 release.
  rev = "03bfd7fa6b43cb5cde8f060b01ffb526eda0d7b3";
  hash = "sha256-g9Fy//E3fYfYg+AY5jNVuidp3RMxwwKBeghtFmauL9w=";
  passthru = {
    inherit version;
    engineVersion = "0.1.99"; # Linux Qwen + Muse-Glimmer
  };
}
