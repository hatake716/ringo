# AirDrop の Rust 版 (desktop/ringo/apps/airdrop-rs)。
#
# KDE Connect (D-Bus) と LocalSend v2 (HTTPS/TLS + UDP multicast) による
# 近くの端末との共有。GTK4 + libadwaita + rustls + rcgen で実装し、
# desktop/ringo/modules/android-continuity.nix の airdrop.service (--background) および
# デスクトップアプリ本体として使用される。
{
  lib,
  stdenvNoCC,
  rustPlatform,
  pkg-config,
  binutils,
  makeWrapper,
  wrapGAppsHook4,
  desktop-file-utils,
  gtk4,
  libadwaita,
  glib,
  gdk-pixbuf,
  pango,
  librsvg,
  adwaita-icon-theme,
  hicolor-icon-theme,
  localPackages,
  ...
}:

let
  macosDesktop = localPackages.ringo-schemas;
  glassSchemaDir = "${macosDesktop}/share/gnome-shell/extensions/desktop@ringo.local/schemas";

  unwrapped = rustPlatform.buildRustPackage {
    pname = "nixos-airdrop-rs-unwrapped";
    version = "1.4.1";
    src = lib.cleanSourceWith {
      src = ../desktop/ringo/apps/airdrop-rs;
      filter = path: type:
        let
          base = builtins.baseNameOf path;
        in
        base != "target" && lib.cleanSourceFilter path type;
    };

    cargoLock = {
      lockFile = ../desktop/ringo/apps/airdrop-rs/Cargo.lock;
    };

    nativeBuildInputs = [
      pkg-config
      binutils
    ];

    buildInputs = [
      adwaita-icon-theme
      glib
      gtk4
      hicolor-icon-theme
      libadwaita
      gdk-pixbuf
      pango
      librsvg
    ];

    postPatch = ''
      rm -f src/style.css
      cp ${../desktop/ringo/apps/airdrop/style.css} src/style.css
    '';

    env = {
      CARGO_BUILD_RUSTFLAGS = "-C debuginfo=0";
    };

    cargoBuildFlags = [ "-p" "airdrop-rs" ];
    cargoTestFlags = [ "-p" "airdrop-rs" ];

    doCheck = true;
    doInstallCheck = false;
  };
in
stdenvNoCC.mkDerivation {
  pname = "nixos-airdrop-rs";
  version = "1.4.1";
  dontUnpack = true;
  dontBuild = true;
  dontWrapGApps = true;

  nativeBuildInputs = [
    makeWrapper
    wrapGAppsHook4
    desktop-file-utils
  ];

  buildInputs = [
    adwaita-icon-theme
    glib
    gtk4
    hicolor-icon-theme
    libadwaita
    gdk-pixbuf
    pango
    librsvg
  ];

  installPhase = ''
    runHook preInstall
    mkdir -p "$out/bin"
    install -Dm644 ${../desktop/ringo/apps/airdrop/org.nixos.AirDrop.desktop} \
      "$out/share/applications/org.nixos.AirDrop.desktop"
    install -Dm644 ${../desktop/ringo/apps/airdrop/org.nixos.AirDrop.svg} \
      "$out/share/icons/hicolor/scalable/apps/org.nixos.AirDrop.svg"

    desktop-file-validate "$out/share/applications/org.nixos.AirDrop.desktop"
    runHook postInstall
  '';

  preFixup = ''
    ln -s "${unwrapped}/bin/airdrop-rs" "$out/bin/airdrop-rs"
    # 描画は常にソフトウェア (GPU を触らせず Windows 11 VM の GPU パススルーと競合させない)
    makeWrapper "${unwrapped}/bin/airdrop-rs" "$out/bin/airdrop" \
      --set RINGO_DESKTOP_SCHEMA_DIR ${glassSchemaDir} \
      --set GSK_RENDERER cairo \
      --set GDK_DISABLE "gl,vulkan,dmabuf" \
      "''${gappsWrapperArgs[@]}"
  '';

  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    test -x "$out/bin/airdrop"
    test -x "$out/bin/airdrop-rs"

    "$out/bin/airdrop" --help > help.txt
    grep -q -- '--text' help.txt
    grep -q -- '--background' help.txt

    grep -aqF 'GSK_RENDERER=cairo' "$out/bin/airdrop"
    grep -aqF 'GDK_DISABLE=gl,vulkan,dmabuf' "$out/bin/airdrop"
    grep -aqF "RINGO_DESKTOP_SCHEMA_DIR=${glassSchemaDir}" "$out/bin/airdrop"
    test -f "$out/share/applications/org.nixos.AirDrop.desktop"
    test -f "$out/share/icons/hicolor/scalable/apps/org.nixos.AirDrop.svg"
    runHook postInstallCheck
  '';

  passthru = {
    tests = unwrapped.tests;
  };

  meta = {
    description = "AirDrop-style file and text sharing via KDE Connect and LocalSend (Rust)";
    license = lib.licenses.mit;
    mainProgram = "airdrop";
    platforms = lib.platforms.linux;
  };
}
