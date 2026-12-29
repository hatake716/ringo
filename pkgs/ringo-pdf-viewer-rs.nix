# Ringo PDF ビューアー (Rust + GTK4 / libadwaita + Poppler: desktop/ringo/apps/gtk-apps-rs/crates/ringo-pdf-viewer)。
{
  lib,
  pkgs,
  localPackages,
  ...
}:

let
  ringoSchemas = localPackages.ringo-schemas;
  glassSchemaDir = "${ringoSchemas}/share/gnome-shell/extensions/desktop@ringo.local/schemas";
  appId = "org.ringo.PdfViewer";
  desktop = pkgs.makeDesktopItem {
    name = appId;
    desktopName = "PDF ビューアー";
    genericName = "PDF Viewer";
    comment = "Liquid Glass・サムネイル・検索ハイライト対応の Ringo PDF ビューアー";
    exec = "ringo-pdf-viewer %U";
    icon = appId;
    categories = [ "Office" "Viewer" ];
    keywords = [ "pdf" "document" "viewer" "ドキュメント" ];
    mimeTypes = [
      "application/pdf"
    ];
    terminal = false;
    startupNotify = true;
    startupWMClass = appId;
  };
in
pkgs.stdenvNoCC.mkDerivation {
  pname = "ringo-pdf-viewer-rs";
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
    pkgs.poppler
  ];

  dontBuild = true;
  dontWrapGApps = true;

  installPhase = ''
    runHook preInstall
    mkdir -p "$out/bin"
    install -Dm644 ${pkgs.whitesur-icon-theme}/share/icons/WhiteSur/apps/scalable/accessories-document-viewer.svg \
      "$out/share/icons/hicolor/scalable/apps/${appId}.svg"
    install -Dm644 ${desktop}/share/applications/${appId}.desktop \
      "$out/share/applications/${appId}.desktop"
    desktop-file-validate "$out/share/applications/${appId}.desktop"
    runHook postInstall
  '';

  postFixup = ''
    makeWrapper ${localPackages.gtk-apps-rs.apps.ringo-pdf-viewer}/bin/ringo-pdf-viewer-bin "$out/bin/ringo-pdf-viewer" \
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
    "$out/bin/ringo-pdf-viewer" --version
    xvfb-run -a env GDK_BACKEND=x11 GSK_RENDERER=cairo GTK_A11Y=none ADW_DISABLE_PORTAL=1 \
      sh -eu -c '"$1" --self-check; "$1" --smoke-test' _ "$out/bin/ringo-pdf-viewer"
    runHook postInstallCheck
  '';

  passthru = {
    tests = localPackages.gtk-apps-rs.apps.ringo-pdf-viewer.tests or { };
  };

  meta = {
    description = "Ringo Liquid Glass PDF viewer (Rust + GTK4/libadwaita + Poppler)";
    license = lib.licenses.mit;
    mainProgram = "ringo-pdf-viewer";
    platforms = lib.platforms.linux;
  };
}
