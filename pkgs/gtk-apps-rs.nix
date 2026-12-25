# Category 1 GTK4 / libadwaita デスクトップアプリ群の共通 Rust ワークスペース (desktop/ringo/apps/gtk-apps-rs)。
#
# 個別パッケージ (about-this-computer-rs,
# agent-memory-manager-rs, android-mirroring-rs, system-manager-rs,
# system-settings-rs) がこの出力のバイナリをラップして配布する。
{
  lib,
  gtkWorkspaces,
  ...
}:

let
  appPackages = [
    "-p about-this-computer"
    "-p agent-memory-cli"
    "-p agent-memory-manager"
    "-p android-mirroring"
    "-p system-manager"
    "-p system-settings"
    "-p ringo-calculator"
    "-p ringo-text-editor"
    "-p ringo-image-viewer"
    "-p ringo-pdf-viewer"
    "-p ringo-software"
    "-p ringo-tour"
  ];
  libPackages = [
    "-p app-common"
    "-p common-glass"
    "-p agent-memory-core"
  ];
in
gtkWorkspaces.mkDesktopGtkPackage {
  pname = "gtk-apps-rs";
  version = "0.1.0";

  overlaySubdirs = [
    "apps/gtk-apps-rs"
    "shell/ringo-common"
  ];
  fileset = [
    ../desktop/ringo/apps/gtk-apps-rs
    ../desktop/ringo/shell/ringo-common
  ];

  cargoExtraArgs = lib.concatStringsSep " " appPackages;
  cargoTestExtraArgs = lib.concatStringsSep " " (appPackages ++ libPackages);

  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    for bin in \
      nixos-about-bin \
      agent-memory-bin \
      agent-memory-manager-bin \
      android-mirroring-bin \
      system-manager-bin \
      fan-studio-setup-bin \
      system-settings-bin \
      ringo-calculator-bin \
      ringo-text-editor-bin \
      ringo-image-viewer-bin \
      ringo-pdf-viewer-bin \
      ringo-software-bin \
      ringo-tour-bin; do
      test -x "$out/bin/$bin"
    done
    runHook postInstallCheck
  '';

  meta = {
    description = "Rust implementations of GTK4/libadwaita NixOS desktop apps";
    license = lib.licenses.mit;
    platforms = lib.platforms.linux;
  };
}
