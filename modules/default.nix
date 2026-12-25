# modules/default.nix — システム基盤モジュールのインデックス。
# 個々の設定は各 .nix が所有する。ここは読み込み順だけを持つ。
{
  imports = [
    ./ringo-profile.nix
    ./boot.nix
    ./hardware.nix
    ./storage.nix
    ./googledrive.nix
    ./performance.nix
    ./locale.nix
    ./fonts.nix
    ./network.nix
    ./services.nix
    ./gaming.nix
    ./virtualisation.nix
    ./packages.nix
    ./flatpak.nix
    ./strata.nix
    ./opencode.nix
    ./android-dev.nix
    ./maintenance.nix
    ./auto-prebuild.nix
  ];
}
