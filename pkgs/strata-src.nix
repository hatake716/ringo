# Upstream Strata source for the Python server and local gfx1101 HIP build.
{ pkgs, ... }:
let
  version = "0.2.37";
in
pkgs.fetchFromGitHub {
  name = "strata-source-${version}";
  owner = "Niko1221";
  repo = "Strata";
  # Source commit recorded in the official v0.2.37 / Control 0.1.89 release.
  rev = "7c98495a367b22cd968bb46f0a474058dbaf377b";
  hash = "sha256-UIaIfT+2Ec1XYR3nYkhcRCng5kVYOULBVYiCF1CbUKs=";
  passthru = {
    inherit version;
    engineVersion = "0.1.89"; # Linux Qwen
  };
}
