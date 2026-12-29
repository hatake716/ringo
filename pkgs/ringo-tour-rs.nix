# Ringo ツアーガイド (初回起動オンボーディング & 使い方・保守ガイド: desktop/ringo/apps/gtk-apps-rs/crates/ringo-tour)。
{
  lib,
  pkgs,
  localPackages,
  ...
}:

let
  ringoSchemas = localPackages.ringo-schemas;
  glassSchemaDir = "${ringoSchemas}/share/gnome-shell/extensions/desktop@ringo.local/schemas";
  appId = "org.ringo.Tour";
  desktop = pkgs.makeDesktopItem {
    name = appId;
    desktopName = "Ringo ツアーガイド";
    genericName = "Welcome Tour";
    comment = "Ringo OS の特徴・使い方・初回アップデート・AI エージェント保守ガイド";
    exec = "ringo-tour";
    icon = appId;
    categories = [ "Utility" "Documentation" "System" ];
    keywords = [ "tour" "welcome" "guide" "help" "update" "ai" "ツアー" "ガイド" "初回" "使い方" "保守" ];
    terminal = false;
    startupNotify = true;
    startupWMClass = appId;
  };
in
pkgs.stdenvNoCC.mkDerivation {
  pname = "ringo-tour-rs";
  version = "0.1.0";
  dontUnpack = true;

  nativeBuildInputs = [
    pkgs.wrapGAppsHook4
    pkgs.makeWrapper
    pkgs.desktop-file-utils
  ];

  buildInputs = [
    pkgs.adwaita-icon-theme
    pkgs.gdk-pixbuf
    pkgs.glib
    pkgs.gtk4
    pkgs.hicolor-icon-theme
    pkgs.libadwaita
    pkgs.librsvg
  ];

  dontBuild = true;
  dontWrapGApps = true;

  installPhase = ''
    runHook preInstall
    mkdir -p "$out/bin" "$out/share/ringo-tour"
    cp -r ${../desktop/ringo/apps/ringo-tour/screenshots} "$out/share/ringo-tour/screenshots"
    ${localPackages.ringo-tools-rs}/bin/ringo-tuigreet-theme-sync \
      --render-default-plymouth-logo "$out/share/icons/hicolor/512x512/apps/${appId}.png"
    install -Dm644 ${desktop}/share/applications/${appId}.desktop \
      "$out/share/applications/${appId}.desktop"
    desktop-file-validate "$out/share/applications/${appId}.desktop"
    runHook postInstall
  '';

  postFixup = ''
    makeWrapper ${localPackages.gtk-apps-rs.apps.ringo-tour}/bin/ringo-tour-bin "$out/bin/ringo-tour" \
      --set-default DISABLE_LSFGVK 1 \
      --set-default DISABLE_LSFGVK_DUAL_GPU 1 \
      --set RINGO_DESKTOP_SCHEMA_DIR ${glassSchemaDir} \
      --set RINGO_TOUR_ASSETS_DIR "$out/share/ringo-tour/screenshots" \
      "''${gappsWrapperArgs[@]}"
  '';

  doInstallCheck = true;
  nativeInstallCheckInputs = [ pkgs.xvfb-run ];
  installCheckPhase = ''
    runHook preInstallCheck
    export HOME="$TMPDIR/home"
    export XDG_STATE_HOME="$TMPDIR/state"
    mkdir -p "$HOME" "$XDG_STATE_HOME"
    "$out/bin/ringo-tour" --version
    xvfb-run -a env GDK_BACKEND=x11 GSK_RENDERER=cairo GTK_A11Y=none ADW_DISABLE_PORTAL=1 \
      sh -eu -c '"$1" --self-check; "$1" --smoke-test' _ "$out/bin/ringo-tour"
    runHook postInstallCheck
  '';

  passthru = {
    tests = localPackages.gtk-apps-rs.apps.ringo-tour.tests or { };
  };

  meta = {
    description = "Graphical first-boot welcome tour and maintenance guide for Ringo OS (Rust + GTK4/libadwaita)";
    license = lib.licenses.mit;
    mainProgram = "ringo-tour";
    platforms = lib.platforms.linux;
  };
}
