# Category 1 GTK4 / libadwaita デスクトップアプリ群の共通 Rust ワークスペース (desktop/ringo/apps/gtk-apps-rs)。
#
# 個別パッケージ (about-this-computer-rs,
# agent-memory-manager-rs, android-mirroring-rs, system-manager-rs,
# system-settings-rs) がこの出力のバイナリをラップして配布する。
{
  lib,
  rustPlatform,
  pkg-config,
  glib,
  gtk4,
  libadwaita,
  gdk-pixbuf,
  pango,
  librsvg,
  cairo,
  poppler,
  sqlite,
  gnome-online-accounts,
  ...
}:

rustPlatform.buildRustPackage {
  pname = "gtk-apps-rs";
  version = "0.1.0";
  src = lib.fileset.toSource {
    root = ../desktop/ringo;
    fileset = lib.fileset.difference
      (lib.fileset.unions [
        ../desktop/ringo/apps/gtk-apps-rs
        ../desktop/ringo/shell/ringo-common
      ])
      (lib.fileset.unions [
        (lib.fileset.maybeMissing ../desktop/ringo/apps/gtk-apps-rs/target)
        (lib.fileset.maybeMissing ../desktop/ringo/shell/ringo-common/target)
      ]);
  };
  sourceRoot = "source/apps/gtk-apps-rs";

  cargoLock = {
    lockFile = ../desktop/ringo/apps/gtk-apps-rs/Cargo.lock;
  };

  nativeBuildInputs = [
    pkg-config
  ];

  buildInputs = [
    glib
    gtk4
    libadwaita
    gdk-pixbuf
    pango
    librsvg
    cairo
    poppler
    sqlite
    gnome-online-accounts
  ];

  env.CARGO_BUILD_RUSTFLAGS = "-C debuginfo=0";

  doCheck = true;

  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    for bin in \
      nixos-about-bin \
      agent-memory-bin \
      agent-memory-manager-bin \
      notchnux-drop-helper-bin \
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
