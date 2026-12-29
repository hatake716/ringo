# Android ミラーリング (Rust 版: desktop/ringo/apps/gtk-apps-rs/crates/android-mirroring)。
{
  lib,
  localPackages,
  stdenvNoCC,
  makeWrapper,
  wrapGAppsHook4,
  desktop-file-utils,
  gtk4,
  libadwaita,
  glib,
  adwaita-icon-theme,
  hicolor-icon-theme,
  scrcpy,
  android-tools,
  xvfb-run,
}:

let
  macosDesktop = localPackages.ringo-schemas;
  glassSchemaDir = "${macosDesktop}/share/gnome-shell/extensions/desktop@ringo.local/schemas";
  platformTools = android-tools;
  scrcpyMirroring = scrcpy.overrideAttrs (old: {
    patches = (old.patches or [ ]) ++ [ ./patches/scrcpy-uhid-no-desktop-ime.patch ];
  });
  appId = "org.nixos.AndroidMirroring";
in
stdenvNoCC.mkDerivation {
  pname = "android-mirroring-rs";
  version = "1.0.0";
  dontUnpack = true;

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
  ];

  dontBuild = true;
  dontWrapGApps = true;

  installPhase = ''
    runHook preInstall

    install -Dm644 ${../desktop/ringo/apps/android-mirroring}/${appId}.desktop \
      "$out/share/applications/${appId}.desktop"
    install -Dm644 ${../desktop/ringo/apps/android-mirroring}/${appId}.svg \
      "$out/share/icons/hicolor/scalable/apps/${appId}.svg"

    mkdir -p "$out/share/dbus-1/services"
    substitute ${../desktop/ringo/apps/android-mirroring}/${appId}.service.in \
      "$out/share/dbus-1/services/${appId}.service" \
      --subst-var-by bindir "$out/bin"

    desktop-file-validate "$out/share/applications/${appId}.desktop"
    grep -q "^Exec=$out/bin/android-mirroring --gapplication-service$" \
      "$out/share/dbus-1/services/${appId}.service"

    mkdir -p "$out/bin"
    runHook postInstall
  '';

  preFixup = ''
    makeWrapper ${localPackages.gtk-apps-rs.apps.android-mirroring}/bin/android-mirroring-bin "$out/bin/android-mirroring" \
      --set-default DISABLE_LSFGVK 1 \
      --set-default DISABLE_LSFGVK_DUAL_GPU 1 \
      --set-default ADB ${platformTools}/bin/adb \
      --set RINGO_DESKTOP_SCHEMA_DIR ${glassSchemaDir} \
      --prefix PATH : ${
        lib.makeBinPath [
          scrcpyMirroring
          platformTools
        ]
      } \
      "''${gappsWrapperArgs[@]}"
  '';

  doInstallCheck = true;
  nativeInstallCheckInputs = [ xvfb-run ];
  installCheckPhase = ''
    runHook preInstallCheck
    test -x "$out/bin/android-mirroring"
    HOME="$TMPDIR" XDG_CACHE_HOME="$TMPDIR" \
      "$out/bin/android-mirroring" --help > help.txt
    grep -q -- "--camera" help.txt
    grep -q -- "--stop-mirroring" help.txt
    HOME="$TMPDIR" XDG_CACHE_HOME="$TMPDIR" \
      xvfb-run -a env GDK_BACKEND=x11 GSK_RENDERER=cairo GTK_A11Y=none \
      "$out/bin/android-mirroring" --self-check
    runHook postInstallCheck
  '';

  passthru = {
    tests = localPackages.gtk-apps-rs.apps.android-mirroring.tests or { };
  };

  meta = {
    description = "macOS-style Android phone mirroring and continuity camera for GNOME (Rust)";
    license = lib.licenses.mit;
    mainProgram = "android-mirroring";
    platforms = lib.platforms.linux;
  };
}
