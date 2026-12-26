# X ビューアー (GTK4 + libadwaita + WebKitGTK 6.0 Rust 版: apps/x-viewer-rs)。
{
  lib,
  stdenvNoCC,
  localPackages,
  gtkWorkspaces,
  makeWrapper,
  wrapGAppsHook4,
  makeDesktopItem,
  desktop-file-utils,
  librsvg,
  xvfb-run,
  webkitgtk_6_0,
  libsoup_3,
  glib-networking,
  gtk4,
  libadwaita,
  glib,
  gdk-pixbuf,
  pango,
  adwaita-icon-theme,
  hicolor-icon-theme,
  gst_all_1,
  ...
}:

let
  ringoSchemas = localPackages.ringo-schemas;
  glassSchemaDir = "${ringoSchemas}/share/gnome-shell/extensions/desktop@ringo.local/schemas";

  desktopItem = makeDesktopItem {
    name = "org.nixos.XViewer";
    desktopName = "X ビューアー";
    genericName = "X の3カラム閲覧アプリ";
    comment = "おすすめ・フォロー中・任意のXタイムラインを同時に表示";
    exec = "x-viewer";
    icon = "org.nixos.XViewer";
    categories = [ "Network" ];
    keywords = [ "X" "Twitter" "タイムライン" ];
    startupWMClass = "org.nixos.XViewer";
    startupNotify = true;
  };

  unwrapped = gtkWorkspaces.mkAppsGtkPackage {
    pname = "x-viewer-rs-unwrapped";
    version = "1.0.6";
    memberDir = "x-viewer-rs";
    memberPackage = "x-viewer-rs";
    fileset = [
      ../apps/x-viewer-rs/Cargo.toml
      ../apps/x-viewer-rs/src
      ../apps/x-viewer-rs/assets
    ];
  };
in
stdenvNoCC.mkDerivation {
  pname = "x-viewer-rs";
  version = "1.0.6";
  dontUnpack = true;
  dontBuild = true;
  dontWrapGApps = true;

  nativeBuildInputs = [
    makeWrapper
    wrapGAppsHook4
    desktop-file-utils
    librsvg
  ];

  buildInputs = [
    webkitgtk_6_0
    libsoup_3
    glib-networking
    gtk4
    libadwaita
    glib
    gdk-pixbuf
    pango
    librsvg
    adwaita-icon-theme
    hicolor-icon-theme
    gst_all_1.gstreamer
    gst_all_1.gst-plugins-base
    gst_all_1.gst-plugins-good
    gst_all_1.gst-plugins-bad
  ];

  installPhase = ''
    runHook preInstall
    mkdir -p "$out/bin"
    install -Dm644 "${desktopItem}/share/applications/org.nixos.XViewer.desktop" \
      "$out/share/applications/org.nixos.XViewer.desktop"

    mkdir -p "$out/share/icons/hicolor/scalable/apps" "$out/share/icons/hicolor/512x512/apps"
    cp "${../apps/x-viewer/icon.svg}" "$out/share/icons/hicolor/scalable/apps/org.nixos.XViewer.svg"
    rsvg-convert -w 512 -h 512 "${../apps/x-viewer/icon.svg}" \
      > "$out/share/icons/hicolor/512x512/apps/org.nixos.XViewer.png"

    desktop-file-validate "$out/share/applications/org.nixos.XViewer.desktop"
    runHook postInstall
  '';

  preFixup = ''
    makeWrapper "${unwrapped}/bin/x-viewer-bin" "$out/bin/x-viewer" \
      --set-default DISABLE_LSFGVK 1 \
      --set-default DISABLE_LSFGVK_DUAL_GPU 1 \
      --set RINGO_DESKTOP_SCHEMA_DIR "${glassSchemaDir}" \
      "''${gappsWrapperArgs[@]}"
  '';

  doInstallCheck = true;
  nativeInstallCheckInputs = [ xvfb-run ];
  installCheckPhase = ''
    runHook preInstallCheck
    test -x "$out/bin/x-viewer"
    "$out/bin/x-viewer" --self-check | grep -q '"ok":true'
    export HOME="$TMPDIR/home"
    export X_VIEWER_TEST_DIR="$TMPDIR/xviewer-test"
    mkdir -p "$HOME" "$X_VIEWER_TEST_DIR"
    xvfb-run -a env GDK_BACKEND=x11 GSK_RENDERER=cairo GTK_A11Y=none ADW_DISABLE_PORTAL=1 \
      "$out/bin/x-viewer" --smoke-test
    runHook postInstallCheck
  '';

  passthru = {
    tests = unwrapped.tests;
  };

  meta = {
    mainProgram = "x-viewer";
    license = lib.licenses.mit;
    platforms = lib.platforms.linux;
    description = "X公式Web版を最大3カラムで閲覧するデスクトップアプリ (Rust + WebKitGTK 6.0)";
  };
}
