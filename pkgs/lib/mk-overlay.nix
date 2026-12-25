{ crane ? null, kernelPkgs ? null }:
final: prev:
{
  localPackages = import ../default.nix {
    pkgs = final;
    upstreamPkgs = prev;
    inherit crane kernelPkgs;
  };
}
