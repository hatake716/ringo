# Ringo 画像ビューアー (Rust + GTK4 / libadwaita: desktop/ringo/apps/gtk-apps-rs/crates/ringo-image-viewer)。
{
  lib,
  pkgs,
  localPackages,
  ...
}:

let
  ringoSchemas = localPackages.ringo-schemas;
  glassSchemaDir = "${ringoSchemas}/share/gnome-shell/extensions/desktop@ringo.local/schemas";
  appId = "org.ringo.ImageViewer";
  pixbufLoaders = pkgs.runCommand "ringo-image-viewer-pixbuf-loaders.cache" { } ''
    cat ${pkgs.librsvg}/${pkgs.gdk-pixbuf.binaryDir}/loaders.cache \
        ${pkgs.webp-pixbuf-loader}/${pkgs.gdk-pixbuf.binaryDir}/webp-loaders.cache \
        ${pkgs.libjxl}/${pkgs.gdk-pixbuf.binaryDir}/jxl-loaders.cache > "$out"
    grep -q svg "$out" && grep -q webp "$out"
  '';
  desktop = pkgs.makeDesktopItem {
    name = appId;
    desktopName = "画像ビューアー";
    genericName = "Image Viewer";
    comment = "Liquid Glass・WebP/JXL/SVG/GIF 対応の Ringo 画像ビューアー";
    exec = "ringo-image-viewer %U";
    icon = appId;
    categories = [ "Graphics" "Viewer" ];
    keywords = [ "image" "viewer" "photo" "画像" "写真" ];
    mimeTypes = [
      "image/png"
      "image/jpeg"
      "image/webp"
      "image/gif"
      "image/svg+xml"
      "image/bmp"
      "image/tiff"
      "image/jxl"
    ];
    terminal = false;
    startupNotify = true;
    startupWMClass = appId;
  };
in
pkgs.stdenvNoCC.mkDerivation {
  pname = "ringo-image-viewer-rs";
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
    mkdir -p "$out/bin"
    install -Dm644 ${pkgs.whitesur-icon-theme}/share/icons/WhiteSur/apps/scalable/accessories-image-viewer.svg \
      "$out/share/icons/hicolor/scalable/apps/${appId}.svg"
    install -Dm644 ${desktop}/share/applications/${appId}.desktop \
      "$out/share/applications/${appId}.desktop"
    desktop-file-validate "$out/share/applications/${appId}.desktop"
    runHook postInstall
  '';

  postFixup = ''
    makeWrapper ${localPackages.gtk-apps-rs.apps.ringo-image-viewer}/bin/ringo-image-viewer-bin "$out/bin/ringo-image-viewer" \
      --set-default DISABLE_LSFGVK 1 \
      --set-default DISABLE_LSFGVK_DUAL_GPU 1 \
      --set RINGO_DESKTOP_SCHEMA_DIR ${glassSchemaDir} \
      "''${gappsWrapperArgs[@]}" \
      --set GDK_PIXBUF_MODULE_FILE ${pixbufLoaders}
  '';

  doInstallCheck = true;
  nativeInstallCheckInputs = [ pkgs.xvfb-run ];
  installCheckPhase = ''
    runHook preInstallCheck
    export HOME="$TMPDIR/home"
    mkdir -p "$HOME"
    "$out/bin/ringo-image-viewer" --version
    xvfb-run -a env GDK_BACKEND=x11 GSK_RENDERER=cairo GTK_A11Y=none ADW_DISABLE_PORTAL=1 \
      sh -eu -c '"$1" --self-check; "$1" --smoke-test' _ "$out/bin/ringo-image-viewer"
    runHook postInstallCheck
  '';

  passthru = {
    tests = localPackages.gtk-apps-rs.apps.ringo-image-viewer.tests or { };
  };

  meta = {
    description = "Ringo Liquid Glass image viewer (Rust + GTK4/libadwaita)";
    license = lib.licenses.mit;
    mainProgram = "ringo-image-viewer";
    platforms = lib.platforms.linux;
  };
}
