# 上流の名前を置き換えず、専用の名前空間を公開する。
final: prev:
{
  localPackages = import ./default.nix {
    pkgs = final;
    upstreamPkgs = prev;
  };
}
