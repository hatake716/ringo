# Ringo 電卓 (Rust + GTK4 / libadwaita: desktop/ringo/apps/gtk-apps-rs/crates/ringo-calculator)。
{
  lib,
  pkgs,
  localPackages,
  ...
}:

let
  ringoSchemas = localPackages.ringo-schemas;
  glassSchemaDir = "${ringoSchemas}/share/gnome-shell/extensions/desktop@ringo.local/schemas";
  appId = "org.ringo.Calculator";
  desktop = pkgs.makeDesktopItem {
    name = appId;
    desktopName = "電卓";
    genericName = "Calculator";
    comment = "Liquid Glass・Matugen 対応の Ringo 電卓（基本・関数）";
    exec = "ringo-calculator";
    icon = appId;
    categories = [ "Utility" "Calculator" ];
    keywords = [ "calc" "calculator" "math" "電卓" "計算" ];
    terminal = false;
    startupNotify = true;
    startupWMClass = appId;
  };
in
pkgs.stdenvNoCC.mkDerivation {
  pname = "ringo-calculator-rs";
  version = "0.1.0";
  dontUnpack = true;

  nativeBuildInputs = [
    pkgs.wrapGAppsHook4
    pkgs.makeWrapper
    pkgs.desktop-file-utils
  ];

  buildInputs = [
    pkgs.adwaita-icon-theme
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
    mkdir -p "$out/bin"
    install -Dm644 ${pkgs.whitesur-icon-theme}/share/icons/WhiteSur/apps/scalable/accessories-calculator.svg \
      "$out/share/icons/hicolor/scalable/apps/${appId}.svg"
    install -Dm644 ${desktop}/share/applications/${appId}.desktop \
      "$out/share/applications/${appId}.desktop"
    desktop-file-validate "$out/share/applications/${appId}.desktop"
    runHook postInstall
  '';

  postFixup = ''
    makeWrapper ${localPackages.gtk-apps-rs.apps.ringo-calculator}/bin/ringo-calculator-bin "$out/bin/ringo-calculator" \
      --set-default DISABLE_LSFGVK 1 \
      --set-default DISABLE_LSFGVK_DUAL_GPU 1 \
      --set RINGO_DESKTOP_SCHEMA_DIR ${glassSchemaDir} \
      "''${gappsWrapperArgs[@]}"
  '';

  doInstallCheck = true;
  nativeInstallCheckInputs = [ pkgs.xvfb-run ];
  installCheckPhase = ''
    runHook preInstallCheck
    export HOME="$TMPDIR/home"
    mkdir -p "$HOME"
    "$out/bin/ringo-calculator" --version
    xvfb-run -a env GDK_BACKEND=x11 GSK_RENDERER=cairo GTK_A11Y=none ADW_DISABLE_PORTAL=1 \
      sh -eu -c '"$1" --self-check; "$1" --smoke-test' _ "$out/bin/ringo-calculator"
    runHook postInstallCheck
  '';

  passthru = {
    tests = localPackages.gtk-apps-rs.apps.ringo-calculator.tests or { };
  };

  meta = {
    description = "Ringo Liquid Glass calculator (Rust + GTK4/libadwaita)";
    license = lib.licenses.mit;
    mainProgram = "ringo-calculator";
    platforms = lib.platforms.linux;
  };
}
