# Ringo ソフトウェア / App Store (Rust + GTK4 / libadwaita: desktop/ringo/apps/gtk-apps-rs/crates/ringo-software)。
{
  lib,
  pkgs,
  localPackages,
  ...
}:

let
  ringoSchemas = localPackages.ringo-schemas;
  glassSchemaDir = "${ringoSchemas}/share/gnome-shell/extensions/desktop@ringo.local/schemas";
  appStoreIconsDir = ../desktop/ringo/themes/ringo-app-store/icons;
  appId = "org.ringo.Software";
  pixbufLoaders = pkgs.runCommand "ringo-software-pixbuf-loaders.cache" { } ''
    cat ${pkgs.librsvg}/${pkgs.gdk-pixbuf.binaryDir}/loaders.cache \
        ${pkgs.webp-pixbuf-loader}/${pkgs.gdk-pixbuf.binaryDir}/webp-loaders.cache \
        ${pkgs.libjxl}/${pkgs.gdk-pixbuf.binaryDir}/jxl-loaders.cache > "$out"
    grep -q svg "$out" && grep -q webp "$out"
  '';
  desktop = pkgs.makeDesktopItem {
    name = appId;
    desktopName = "ソフトウェア";
    genericName = "App Store";
    comment = "macOS App Store 風の Ringo 標準ソフトウェアストア（NixOS 宣言的 Flatpak 管理対応）";
    exec = "ringo-software %U";
    icon = appId;
    categories = [ "System" "PackageManager" "GTK" ];
    keywords = [
      "App Store"
      "Store"
      "Software"
      "Flatpak"
      "Flathub"
      "Install"
      "Uninstall"
      "Updates"
      "ソフトウェア"
      "アプリ"
      "ストア"
      "更新"
      "インストール"
      "アンインストール"
    ];
    mimeTypes = [
      "x-scheme-handler/appstream"
      "x-scheme-handler/flatpak+https"
      "application/vnd.flatpak.ref"
      "application/vnd.flatpak"
      "application/vnd.flatpak.repo"
    ];
    terminal = false;
    startupNotify = true;
    startupWMClass = appId;
  };
in
pkgs.stdenvNoCC.mkDerivation {
  pname = "ringo-software-rs";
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
    mkdir -p "$out/bin" "$out/share/icons/hicolor/scalable/actions"
    install -Dm644 ${pkgs.whitesur-icon-theme}/share/icons/WhiteSur/apps/scalable/softwarecenter.svg \
      "$out/share/icons/hicolor/scalable/apps/${appId}.svg"
    for svg in ${appStoreIconsDir}/app-store-*-symbolic.svg; do
      install -Dm644 "$svg" "$out/share/icons/hicolor/scalable/actions/$(basename "$svg")"
    done
    install -Dm644 ${desktop}/share/applications/${appId}.desktop \
      "$out/share/applications/${appId}.desktop"
    desktop-file-validate "$out/share/applications/${appId}.desktop"
    runHook postInstall
  '';

  postFixup = ''
    makeWrapper ${localPackages.gtk-apps-rs.apps.ringo-software}/bin/ringo-software-bin "$out/bin/ringo-software" \
      --set-default DISABLE_LSFGVK 1 \
      --set-default DISABLE_LSFGVK_DUAL_GPU 1 \
      --set RINGO_DESKTOP_SCHEMA_DIR ${glassSchemaDir} \
      --prefix XDG_DATA_DIRS : "$out/share" \
      --prefix PATH : ${lib.makeBinPath [
        pkgs.flatpak
        pkgs.curl
        pkgs.gzip
        pkgs.fwupd
        pkgs.xdg-utils
        pkgs.systemd
        pkgs.git
      ]} \
      "''${gappsWrapperArgs[@]}" \
      --set GDK_PIXBUF_MODULE_FILE ${pixbufLoaders}
  '';

  doInstallCheck = true;
  nativeInstallCheckInputs = [ pkgs.xvfb-run ];
  installCheckPhase = ''
    runHook preInstallCheck
    export HOME="$TMPDIR/home"
    mkdir -p "$HOME"
    "$out/bin/ringo-software" --version
    xvfb-run -a env GDK_BACKEND=x11 GSK_RENDERER=cairo GTK_A11Y=none ADW_DISABLE_PORTAL=1 \
      sh -eu -c '"$1" --self-check; "$1" --smoke-test' _ "$out/bin/ringo-software"
    runHook postInstallCheck
  '';

  passthru = {
    tests = localPackages.gtk-apps-rs.apps.ringo-software.tests or { };
  };

  meta = {
    description = "Ringo macOS App Store-inspired software store (Rust + GTK4/libadwaita)";
    license = lib.licenses.mit;
    mainProgram = "ringo-software";
    platforms = lib.platforms.linux;
  };
}
