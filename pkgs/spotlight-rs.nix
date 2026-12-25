# Nix-Spotlight の Rust 版。
#
# 本体は apps/spotlight-rs。desktop/macos/apps.nix と desktop/ringo/modules/spotlight-mouse.nix
# がこのパッケージを既定の nix-spotlight として使用する。
#
# src/style.css は開発用の symlink。
# Flake の src コピーでは切れるため、ビルド時に実ファイルへ置き換える。
{
  lib,
  stdenvNoCC,
  gtkWorkspaces,
  makeWrapper,
  wrapGAppsHook4,
  gtk4,
  libadwaita,
  glib,
  gdk-pixbuf,
  adwaita-icon-theme,
  hicolor-icon-theme,
  curl,
  codex,
  localPackages,
  ...
}:

let
  macosDesktop = localPackages.ringo-schemas;
  glassSchemaDir = "${macosDesktop}/share/gnome-shell/extensions/desktop@ringo.local/schemas";

  unwrapped = gtkWorkspaces.mkDesktopGtkPackage {
    pname = "nix-spotlight-rs-unwrapped";
    version = "0.1.0";

    overlaySubdirs = [
      "apps/spotlight-rs"
      "apps/spotlight/style.css"
    ];
    fileset = [
      ../desktop/ringo/apps/spotlight-rs
      ../desktop/ringo/apps/spotlight/style.css
    ];

    postPatch = ''
      rm -f spotlight-rs/src/style.css
      cp ${../desktop/ringo/apps/spotlight/style.css} spotlight-rs/src/style.css
    '';

    cargoExtraArgs = "-p spotlight-rs";
  };
in
stdenvNoCC.mkDerivation {
  pname = "nix-spotlight-rs";
  version = "0.1.0";
  dontUnpack = true;
  dontBuild = true;
  dontWrapGApps = true;

  nativeBuildInputs = [
    makeWrapper
    wrapGAppsHook4
  ];

  buildInputs = [
    adwaita-icon-theme
    glib
    gtk4
    hicolor-icon-theme
    libadwaita
    gdk-pixbuf
  ];

  installPhase = ''
    runHook preInstall
    mkdir -p "$out/bin" "$TMPDIR/catalog-codex-home"
    CODEX_HOME="$TMPDIR/catalog-codex-home" \
      ${lib.getExe codex} debug models --bundled > "$TMPDIR/codex-bundled-models.json"
    install -Dm644 /dev/null "$out/share/org.nixos.Spotlight/codex-ask-models.json"
    ${localPackages.ringo-tools-rs}/bin/ringo-build-tool codex-catalog \
      < "$TMPDIR/codex-bundled-models.json" \
      > "$out/share/org.nixos.Spotlight/codex-ask-models.json"

    install -Dm644 ${../desktop/ringo/apps/spotlight/org.nixos.Spotlight.desktop} \
      "$out/share/applications/org.nixos.Spotlight.desktop"
    install -Dm644 ${../desktop/ringo/apps/spotlight/spotlight.svg} \
      "$out/share/icons/hicolor/scalable/apps/org.nixos.Spotlight.svg"
    runHook postInstall
  '';

  preFixup = ''
    makeWrapper "${unwrapped}/bin/spotlight-rs" "$out/bin/nix-spotlight" \
      --set NIXOS_SYSTEM_SETTINGS ${lib.getExe localPackages.system-settings-rs} \
      --set RINGO_DESKTOP_SCHEMA_DIR ${glassSchemaDir} \
      --set SPOTLIGHT_CODEX_CATALOG "$out/share/org.nixos.Spotlight/codex-ask-models.json" \
      --prefix PATH : ${lib.makeBinPath [ curl codex ]} \
      --suffix PATH : /run/current-system/sw/bin \
      "''${gappsWrapperArgs[@]}"
    ln -s nix-spotlight "$out/bin/nix-spotlight-rs"
  '';

  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    test -x "$out/bin/nix-spotlight"
    test -x "$out/bin/nix-spotlight-rs"
    grep -aqF "NIXOS_SYSTEM_SETTINGS" "$out/bin/nix-spotlight"
    grep -aqF "RINGO_DESKTOP_SCHEMA_DIR=${glassSchemaDir}" "$out/bin/nix-spotlight"
    grep -aqF "SPOTLIGHT_CODEX_CATALOG" "$out/bin/nix-spotlight"
    test -s "$out/share/org.nixos.Spotlight/codex-ask-models.json"
    test -f "$out/share/applications/org.nixos.Spotlight.desktop"
    test -f "$out/share/icons/hicolor/scalable/apps/org.nixos.Spotlight.svg"
    runHook postInstallCheck
  '';

  passthru = {
    tests = unwrapped.tests;
  };

  meta = {
    description = "macOS Spotlight-style search overlay for GNOME (Rust)";
    license = lib.licenses.mit;
    mainProgram = "nix-spotlight";
    platforms = lib.platforms.linux;
  };
}
