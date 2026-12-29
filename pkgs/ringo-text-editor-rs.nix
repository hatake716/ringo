# Ringo テキストエディター (Rust + GTK4 / libadwaita: desktop/ringo/apps/gtk-apps-rs/crates/ringo-text-editor)。
{
  lib,
  pkgs,
  localPackages,
  ...
}:

let
  ringoSchemas = localPackages.ringo-schemas;
  glassSchemaDir = "${ringoSchemas}/share/gnome-shell/extensions/desktop@ringo.local/schemas";
  appId = "org.ringo.TextEditor";
  desktop = pkgs.makeDesktopItem {
    name = appId;
    desktopName = "テキストエディター";
    genericName = "Text Editor";
    comment = "マルチタブ・検索置換・Liquid Glass 対応の Ringo テキストエディター";
    exec = "ringo-text-editor %F";
    icon = appId;
    categories = [ "Utility" "TextEditor" ];
    keywords = [ "text" "editor" "note" "テキスト" "エディタ" ];
    mimeTypes = [
      "text/plain"
      "text/markdown"
      "application/json"
      "application/toml"
      "application/x-shellscript"
      "text/csv"
      "text/x-log"
    ];
    terminal = false;
    startupNotify = true;
    startupWMClass = appId;
  };
in
pkgs.stdenvNoCC.mkDerivation {
  pname = "ringo-text-editor-rs";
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
    install -Dm644 ${pkgs.whitesur-icon-theme}/share/icons/WhiteSur/apps/scalable/accessories-text-editor.svg \
      "$out/share/icons/hicolor/scalable/apps/${appId}.svg"
    install -Dm644 ${desktop}/share/applications/${appId}.desktop \
      "$out/share/applications/${appId}.desktop"
    desktop-file-validate "$out/share/applications/${appId}.desktop"
    runHook postInstall
  '';

  postFixup = ''
    makeWrapper ${localPackages.gtk-apps-rs.apps.ringo-text-editor}/bin/ringo-text-editor-bin "$out/bin/ringo-text-editor" \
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
    "$out/bin/ringo-text-editor" --version
    xvfb-run -a env GDK_BACKEND=x11 GSK_RENDERER=cairo GTK_A11Y=none ADW_DISABLE_PORTAL=1 \
      sh -eu -c '"$1" --self-check; "$1" --smoke-test' _ "$out/bin/ringo-text-editor"
    runHook postInstallCheck
  '';

  passthru = {
    tests = localPackages.gtk-apps-rs.apps.ringo-text-editor.tests or { };
  };

  meta = {
    description = "Ringo Liquid Glass multi-tab text editor (Rust + GTK4/libadwaita)";
    license = lib.licenses.mit;
    mainProgram = "ringo-text-editor";
    platforms = lib.platforms.linux;
  };
}
