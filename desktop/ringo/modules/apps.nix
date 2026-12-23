# desktop/apps.nix — デスクトップ用アプリパッケージの統合。
# 順序は意図的: Nix のモジュールマージは逆順で寄与するため、
# youtube-desktop → google-photos → kindle → system-manager の順に並べる。
{ pkgs, ... }:

{
  environment.systemPackages = with pkgs.localPackages; [
    youtube-desktop-rs
    google-photos-rs
    google-maps-rs
    google-calendar-rs
    kindle-rs
    system-manager-rs
    agent-memory-manager-rs
    ringo-calculator-rs
    ringo-text-editor-rs
    ringo-image-viewer-rs
    ringo-pdf-viewer-rs
    ringo-software-rs
    ringo-terminal-rs
    ringo-tour-rs
  ];
}
