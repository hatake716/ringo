# YouTube デスクトップランチャー (Rust 版: desktop/ringo/apps/web-launchers-rs/src/bin/youtube_desktop.rs、
# youtube-prepare-extension-bin、youtube-theme-host-bin)。Chromium 拡張の JS とテストも維持する。
{
  lib,
  stdenvNoCC,
  makeWrapper,
  makeDesktopItem,
  desktop-file-utils,
  chromium,
  unzip,
  nodejs,
  fetchurl,
  glib,
  gsettings-desktop-schemas,
  localPackages,
  ...
}:

let
  desktopItem = makeDesktopItem {
    name = "org.nixos.YouTubeDesktop";
    desktopName = "YouTube";
    genericName = "YouTube";
    comment = "YouTube公式Web版を専用ウィンドウで開きます";
    exec = "youtube-desktop";
    icon = "org.nixos.YouTubeDesktop";
    categories = [ "AudioVideo" "Video" "Player" ];
    keywords = [ "YouTube" "動画" ];
    # Chromium's URL app mode uses this generated app_id on Wayland, ignoring
    # --class. On X11, --class still matches this desktop entry's filename.
    startupWMClass = "chrome-www.youtube.com__-Default";
    startupNotify = true;
  };

  ambientZip = fetchurl {
    url = "https://github.com/WesselKroos/youtube-ambilight/releases/download/2.39.3/youtube-ambilight-v2.39.3-mv3-chromium.zip";
    hash = "sha256-7z07Wezq7rC3TB+vc+QmHUscUc3Fxdt+A2xYXUdmHEQ=";
  };

  ambientLicense = fetchurl {
    url = "https://raw.githubusercontent.com/WesselKroos/youtube-ambilight/2.39.3/LICENSE";
    hash = "sha256-7vMIgrHH2jNvNWISxenQAlg6T4wGXB6FtrRdMnhj6qI=";
  };

  ambientKey = "MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEA3Oo60u7fiAQoRy0Jie+r1vy8zoGe3S2Bji7xNcp02Jxd9oQLIhpPa3PnI8MFG+zchMfG4b3I62yp7ZR/aH+h1MeIT9Bbq6YwQc9kTx3TZ4fgvSRb0nc4dXYlykoQUs7vf4UdHtFo/sKY8OekiCH00WCpKxYX31jH11/LQShPgxlTkZ8lWbrGsbUMRgQwmULjOf4jXrldED7LmnBaPeCyjg+sS3LK5IV6X77GEE8cxNbxT+Aca6KHhk148q3S0kCos9QZ+MJWfszaXX6klVetqTEV1xkjWXs2hDmc8/Mra2T3qEqEPk9+qyPiLJYXWWAoGfw50Rh5WEeN/lWn8FQd8wIDAQAB";
in
stdenvNoCC.mkDerivation {
  pname = "nixos-youtube-desktop-rs";
  version = "1.0.16";

  src = ../desktop/ringo/apps/youtube-desktop;

  nativeBuildInputs = [
    makeWrapper
    desktop-file-utils
    unzip
    nodejs
  ];

  dontBuild = true;
  doCheck = true;

  checkPhase = ''
    runHook preCheck

    if [ -d "extension" ]; then
      for js in extension/*.js; do
        if [ -f "$js" ]; then
          node --check "$js"
        fi
      done
    fi

    if [ -d "tests" ]; then
      for test in tests/*.test.js; do
        if [ -f "$test" ]; then
          node --test "$test"
        fi
      done
    fi

    runHook postCheck
  '';

  installPhase = ''
    runHook preInstall

    mkdir -p "$out/bin" "$out/share/nixos-youtube-desktop"

    if [ -f README.md ]; then
      cp README.md "$out/share/nixos-youtube-desktop/"
    fi

    # Copy extension source and rewrite MV3 service worker fingerprint via Rust helper
    mkdir -p "$out/share/nixos-youtube-desktop/extension"
    cp -r extension/. "$out/share/nixos-youtube-desktop/extension/"
    "${localPackages.web-launchers-rs}/bin/youtube-prepare-extension-bin" \
      "$out/share/nixos-youtube-desktop/extension"

    # Unzip Ambient and inject its public key
    mkdir -p "$out/share/nixos-youtube-desktop/ambient"
    unzip ${ambientZip} -d "$out/share/nixos-youtube-desktop/ambient"
    cp ${ambientLicense} "$out/share/nixos-youtube-desktop/ambient/LICENSE"
    "${localPackages.web-launchers-rs}/bin/youtube-prepare-extension-bin" \
      --set-manifest-key "$out/share/nixos-youtube-desktop/ambient/manifest.json" "${ambientKey}"

    makeWrapper "${localPackages.web-launchers-rs}/bin/youtube-theme-host-bin" "$out/bin/youtube-theme-host" \
      --prefix PATH : "${lib.makeBinPath [ glib ]}" \
      --prefix XDG_DATA_DIRS : "${gsettings-desktop-schemas}/share/gsettings-schemas/${gsettings-desktop-schemas.name}:${localPackages.ringo-schemas}/share/gsettings-schemas/${localPackages.ringo-schemas.name}" \
      --set RINGO_DESKTOP_SCHEMA_DIR "${localPackages.ringo-schemas}/share/gnome-shell/extensions/desktop@ringo.local/schemas"

    makeWrapper "${localPackages.web-launchers-rs}/bin/youtube-desktop-bin" "$out/bin/youtube-desktop" \
      --set CHROMIUM_BIN "${chromium}/bin/chromium" \
      --set YOUTUBE_EXTENSION_DIR "$out/share/nixos-youtube-desktop/extension" \
      --set YOUTUBE_AMBIENT_DIR "$out/share/nixos-youtube-desktop/ambient" \
      --set YOUTUBE_THEME_HOST_BIN "$out/bin/youtube-theme-host"

    mkdir -p "$out/share/applications"
    cp "${desktopItem}/share/applications/org.nixos.YouTubeDesktop.desktop" "$out/share/applications/"

    mkdir -p "$out/share/icons/hicolor/scalable/apps"
    cp icon.svg "$out/share/icons/hicolor/scalable/apps/org.nixos.YouTubeDesktop.svg"

    desktop-file-validate "$out/share/applications/org.nixos.YouTubeDesktop.desktop"

    runHook postInstall
  '';

  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    export HOME="$TMPDIR/home"
    export XDG_DATA_HOME="$TMPDIR/data"
    mkdir -p "$HOME" "$XDG_DATA_HOME"
    test -f "$out/share/nixos-youtube-desktop/extension/build-info.json"
    grep -q '"key"' "$out/share/nixos-youtube-desktop/ambient/manifest.json"
    "$out/bin/youtube-theme-host" --dump > theme.json
    grep -q '"version": 1' theme.json
    grep -q '"light"' theme.json
    grep -q '"dark"' theme.json
    "$out/bin/youtube-desktop" --print-command > cmd.json
    grep -q -- '--app=https://www.youtube.com/?hl=ja&gl=JP' cmd.json
    grep -q -- "$out/share/nixos-youtube-desktop/extension" cmd.json
    grep -q -- "$out/share/nixos-youtube-desktop/ambient" cmd.json
    host_manifest="$XDG_DATA_HOME/nixos-youtube-desktop/profile/NativeMessagingHosts/org.ringo.youtube_theme.json"
    test -f "$host_manifest"
    grep -q -- "$out/bin/youtube-theme-host" "$host_manifest"
    grep -q -- "chrome-extension://khlcddhgakjekeiknonhjibaipkikdjg/" "$host_manifest"
    runHook postInstallCheck
  '';

  meta = {
    mainProgram = "youtube-desktop";
    platforms = lib.platforms.linux;
    description = "YouTube公式Webアプリを専用Chromiumプロファイルで開くアプリ (Rust)";
  };

  passthru = {
    inherit chromium;
  };
}
