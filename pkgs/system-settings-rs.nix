# macOS 風のシステム設定 (Rust 版: desktop/ringo/apps/gtk-apps-rs/crates/system-settings)。
{
  lib,
  stdenvNoCC,
  makeWrapper,
  wrapGAppsHook4,
  gtk4,
  libadwaita,
  glib,
  gdk-pixbuf,
  librsvg,
  libjxl,
  webp-pixbuf-loader,
  runCommand,
  adwaita-icon-theme,
  hicolor-icon-theme,
  gnome-online-accounts,
  wireplumber,
  pipewire,
  cups,
  cups-filters,
  avahi,
  systemd,
  ddcutil,
  util-linux,
  zenity,
  whitesur-icon-theme,
  dbus,
  xvfb-run,
  gsettings-desktop-schemas,
  localPackages,
}:

let
  ringoSchemas = localPackages.ringo-schemas;
  glassSchemaDir = "${ringoSchemas}/share/gnome-shell/extensions/desktop@ringo.local/schemas";

  wallpaperLoaders = runCommand "system-settings-rs-wallpaper-loaders.cache" { } ''
    cat ${librsvg}/${gdk-pixbuf.binaryDir}/loaders.cache \
        ${libjxl}/${gdk-pixbuf.binaryDir}/jxl-loaders.cache \
        ${webp-pixbuf-loader}/${gdk-pixbuf.binaryDir}/webp-loaders.cache > "$out"
  '';
in
stdenvNoCC.mkDerivation {
  pname = "nixos-system-settings-rs";
  version = "1.1.1";
  dontUnpack = true;

  nativeBuildInputs = [
    makeWrapper
    wrapGAppsHook4
    glib
  ];

  buildInputs = [
    gtk4
    libadwaita
    glib
    gdk-pixbuf
    librsvg
    adwaita-icon-theme
    hicolor-icon-theme
    gnome-online-accounts
  ];

  dontConfigure = true;
  dontBuild = true;
  dontWrapGApps = true;

  installPhase = ''
    runHook preInstall

    export GDK_PIXBUF_MODULE_FILE=${wallpaperLoaders}

    schema_dir="$out/share/glib-2.0/schemas"
    mkdir -p "$schema_dir"
    install -m 0644 \
      ${ringoSchemas}/share/gnome-shell/extensions/desktop@ringo.local/schemas/*.gschema.xml \
      "$schema_dir/"
    glib-compile-schemas "$schema_dir"

    macos_desktop_schema="$schema_dir/org.ringo.shell.extensions.desktop.gschema.xml"
    test -f "$macos_desktop_schema"
    grep -q '<key name="appearance-auto" type="b">' "$macos_desktop_schema" || {
      echo "macos-desktop のスキーマに appearance-auto (b) が無い。外観の「自動」が使えない" >&2
      exit 1
    }
    grep -q '<key name="dock-magnification-scale" type="d">' "$macos_desktop_schema" || {
      echo "macos-desktop のスキーマに dock-magnification-scale (d) が無い。Dock の拡大倍率が使えない" >&2
      exit 1
    }
    grep -q '<key name="tiling-window-mode" type="b">' "$macos_desktop_schema" || {
      echo "macos-desktop のスキーマに tiling-window-mode (b) が無い。" >&2
      exit 1
    }
    grep -q '<key name="manual-accent-palette" type="s">' "$macos_desktop_schema" || {
      echo "macos-desktop のスキーマに manual-accent-palette (s) が無い。" >&2
      exit 1
    }

    install -Dm0644 ${../desktop/ringo/apps/system-settings/org.nixos.SystemSettings.desktop} \
      "$out/share/applications/org.nixos.SystemSettings.desktop"
    install -Dm0644 \
      ${whitesur-icon-theme}/share/icons/WhiteSur/apps/scalable/org.gnome.Settings.svg \
      "$out/share/icons/hicolor/scalable/apps/org.nixos.SystemSettings.svg"

    mkdir -p "$out/bin"
    runHook postInstall
  '';

  preFixup = ''
    makeWrapper ${localPackages.gtk-apps-rs}/bin/system-settings-bin "$out/bin/nixos-system-settings" \
      --set-default DISABLE_LSFGVK 1 \
      --set-default DISABLE_LSFGVK_DUAL_GPU 1 \
      --set RINGO_DESKTOP_SCHEMA_DIR ${glassSchemaDir} \
      --prefix PATH : ${lib.makeBinPath [ wireplumber pipewire cups cups-filters avahi systemd dbus ddcutil util-linux zenity ]} \
      "''${gappsWrapperArgs[@]}" \
      --set GDK_PIXBUF_MODULE_FILE ${wallpaperLoaders}
  '';

  doInstallCheck = true;
  nativeInstallCheckInputs = [ dbus xvfb-run ];
  installCheckPhase = ''
    runHook preInstallCheck
    test -x "$out/bin/nixos-system-settings"
    test -f "$out/share/applications/org.nixos.SystemSettings.desktop"
    grep -aqF "RINGO_DESKTOP_SCHEMA_DIR=${glassSchemaDir}" "$out/bin/nixos-system-settings"
    xvfb-run -a dbus-run-session --config-file=${dbus}/share/dbus-1/session.conf -- \
      env HOME="$TMPDIR" XDG_CACHE_HOME="$TMPDIR" GSETTINGS_BACKEND=memory \
      GSETTINGS_SCHEMA_DIR="$out/share/glib-2.0/schemas" \
      RINGO_EXPECT_LIQUID_GLASS=1 \
      XDG_DATA_DIRS="${gsettings-desktop-schemas}/share/gsettings-schemas/${gsettings-desktop-schemas.name}:${gtk4}/share/gsettings-schemas/${gtk4.name}:$out/share:${ringoSchemas}/share:${ringoSchemas}/share/gsettings-schemas/${ringoSchemas.name}" \
      GDK_BACKEND=x11 GSK_RENDERER=cairo GTK_A11Y=none ADW_DISABLE_PORTAL=1 \
      "$out/bin/nixos-system-settings" --self-check
    xvfb-run -a dbus-run-session --config-file=${dbus}/share/dbus-1/session.conf -- \
      env HOME="$TMPDIR" XDG_CACHE_HOME="$TMPDIR" GSETTINGS_BACKEND=memory \
      GSETTINGS_SCHEMA_DIR="$out/share/glib-2.0/schemas" \
      XDG_DATA_DIRS="${gsettings-desktop-schemas}/share/gsettings-schemas/${gsettings-desktop-schemas.name}:${gtk4}/share/gsettings-schemas/${gtk4.name}:$out/share:${ringoSchemas}/share" \
      GDK_BACKEND=x11 GSK_RENDERER=cairo GTK_A11Y=none ADW_DISABLE_PORTAL=1 \
      "$out/bin/nixos-system-settings" --panel appearance --smoke-test
    xvfb-run -a dbus-run-session --config-file=${dbus}/share/dbus-1/session.conf -- \
      env HOME="$TMPDIR" XDG_CACHE_HOME="$TMPDIR" GSETTINGS_BACKEND=memory \
      GSETTINGS_SCHEMA_DIR="$out/share/glib-2.0/schemas" \
      XDG_DATA_DIRS="${gsettings-desktop-schemas}/share/gsettings-schemas/${gsettings-desktop-schemas.name}:${gtk4}/share/gsettings-schemas/${gtk4.name}:$out/share:${ringoSchemas}/share/gsettings-schemas/${ringoSchemas.name}" \
      GDK_BACKEND=x11 GSK_RENDERER=cairo GTK_A11Y=none ADW_DISABLE_PORTAL=1 \
      "$out/bin/nixos-system-settings" --panel desktop --smoke-test
    xvfb-run -a dbus-run-session --config-file=${dbus}/share/dbus-1/session.conf -- \
      env HOME="$TMPDIR" XDG_CACHE_HOME="$TMPDIR" GSETTINGS_BACKEND=memory \
      GSETTINGS_SCHEMA_DIR="$out/share/glib-2.0/schemas" \
      XDG_DATA_DIRS="${gsettings-desktop-schemas}/share/gsettings-schemas/${gsettings-desktop-schemas.name}:${gtk4}/share/gsettings-schemas/${gtk4.name}:$out/share" \
      GDK_BACKEND=x11 GSK_RENDERER=cairo GTK_A11Y=none ADW_DISABLE_PORTAL=1 \
      "$out/bin/nixos-system-settings" --panel system --smoke-test
    xvfb-run -a dbus-run-session --config-file=${dbus}/share/dbus-1/session.conf -- \
      env HOME="$TMPDIR" XDG_CACHE_HOME="$TMPDIR" GSETTINGS_BACKEND=memory \
      GSETTINGS_SCHEMA_DIR="$out/share/glib-2.0/schemas" \
      XDG_DATA_DIRS="${gsettings-desktop-schemas}/share/gsettings-schemas/${gsettings-desktop-schemas.name}:${gtk4}/share/gsettings-schemas/${gtk4.name}:$out/share" \
      GDK_BACKEND=x11 GSK_RENDERER=cairo GTK_A11Y=none ADW_DISABLE_PORTAL=1 \
      "$out/bin/nixos-system-settings" --panel keyboard --smoke-test
    xvfb-run -a dbus-run-session --config-file=${dbus}/share/dbus-1/session.conf -- \
      env HOME="$TMPDIR" XDG_CACHE_HOME="$TMPDIR" GSETTINGS_BACKEND=memory \
      GSETTINGS_SCHEMA_DIR="$out/share/glib-2.0/schemas" \
      XDG_DATA_DIRS="${gsettings-desktop-schemas}/share/gsettings-schemas/${gsettings-desktop-schemas.name}:${gtk4}/share/gsettings-schemas/${gtk4.name}:$out/share" \
      GDK_BACKEND=x11 GSK_RENDERER=cairo GTK_A11Y=none ADW_DISABLE_PORTAL=1 \
      "$out/bin/nixos-system-settings" --panel sound --smoke-test
    xvfb-run -a dbus-run-session --config-file=${dbus}/share/dbus-1/session.conf -- \
      env HOME="$TMPDIR" XDG_CACHE_HOME="$TMPDIR" GSETTINGS_BACKEND=memory \
      GSETTINGS_SCHEMA_DIR="$out/share/glib-2.0/schemas" \
      XDG_DATA_DIRS="${gsettings-desktop-schemas}/share/gsettings-schemas/${gsettings-desktop-schemas.name}:${gtk4}/share/gsettings-schemas/${gtk4.name}:$out/share" \
      GDK_BACKEND=x11 GSK_RENDERER=cairo GTK_A11Y=none ADW_DISABLE_PORTAL=1 \
      "$out/bin/nixos-system-settings" --panel control-center --smoke-test
    xvfb-run -a dbus-run-session --config-file=${dbus}/share/dbus-1/session.conf -- \
      env HOME="$TMPDIR" XDG_CACHE_HOME="$TMPDIR" GSETTINGS_BACKEND=memory \
      GSETTINGS_SCHEMA_DIR="$out/share/glib-2.0/schemas" \
      XDG_DATA_DIRS="${gsettings-desktop-schemas}/share/gsettings-schemas/${gsettings-desktop-schemas.name}:${gtk4}/share/gsettings-schemas/${gtk4.name}:$out/share" \
      GDK_BACKEND=x11 GSK_RENDERER=cairo GTK_A11Y=none ADW_DISABLE_PORTAL=1 \
      "$out/bin/nixos-system-settings" --panel online-accounts --smoke-test
    xvfb-run -a dbus-run-session --config-file=${dbus}/share/dbus-1/session.conf -- \
      env HOME="$TMPDIR" XDG_CACHE_HOME="$TMPDIR" GSETTINGS_BACKEND=memory \
      GSETTINGS_SCHEMA_DIR="$out/share/glib-2.0/schemas" \
      XDG_DATA_DIRS="${gsettings-desktop-schemas}/share/gsettings-schemas/${gsettings-desktop-schemas.name}:${gtk4}/share/gsettings-schemas/${gtk4.name}:$out/share:${ringoSchemas}/share/gsettings-schemas/${ringoSchemas.name}" \
      GDK_BACKEND=x11 GSK_RENDERER=cairo GTK_A11Y=none ADW_DISABLE_PORTAL=1 \
      "$out/bin/nixos-system-settings" --panel power --smoke-test
    xvfb-run -a dbus-run-session --config-file=${dbus}/share/dbus-1/session.conf -- \
      env HOME="$TMPDIR" XDG_CACHE_HOME="$TMPDIR" GSETTINGS_BACKEND=memory \
      GSETTINGS_SCHEMA_DIR="$out/share/glib-2.0/schemas" \
      XDG_DATA_DIRS="${gsettings-desktop-schemas}/share/gsettings-schemas/${gsettings-desktop-schemas.name}:${gtk4}/share/gsettings-schemas/${gtk4.name}:$out/share" \
      GDK_BACKEND=x11 GSK_RENDERER=cairo GTK_A11Y=none ADW_DISABLE_PORTAL=1 \
      "$out/bin/nixos-system-settings" --panel printers --smoke-test
    for panel in applications bluetooth display network software-update; do
      xvfb-run -a dbus-run-session --config-file=${dbus}/share/dbus-1/session.conf -- \
        env HOME="$TMPDIR" XDG_CACHE_HOME="$TMPDIR" GSETTINGS_BACKEND=memory \
        GSETTINGS_SCHEMA_DIR="$out/share/glib-2.0/schemas" \
        XDG_DATA_DIRS="${gsettings-desktop-schemas}/share/gsettings-schemas/${gsettings-desktop-schemas.name}:${gtk4}/share/gsettings-schemas/${gtk4.name}:$out/share:${ringoSchemas}/share/gsettings-schemas/${ringoSchemas.name}" \
        GDK_BACKEND=x11 GSK_RENDERER=cairo GTK_A11Y=none ADW_DISABLE_PORTAL=1 \
        "$out/bin/nixos-system-settings" --panel "$panel" --smoke-test
    done
    runHook postInstallCheck
  '';

  meta = {
    description = "macOS-style system settings for GNOME (Rust)";
    license = lib.licenses.mit;
    mainProgram = "nixos-system-settings";
    platforms = lib.platforms.linux;
  };
}
