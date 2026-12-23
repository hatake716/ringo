# desktop/ringo/modules/default.nix — Ringo 統合デスクトップアプリ・常駐機能のインデックス。
{
  imports = [
    ./boot-splash.nix
    ./android-continuity.nix
    ./spotlight-mouse.nix
    ./music.nix
    ./sunshine-tray.nix
    ./tailscale-tray.nix
    ./win11-usb-tray.nix
    ./apps.nix
    ./tour.nix
    ./fan-studio.nix
  ];
}
