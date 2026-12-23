# Google マップ公式 Web アプリ ランチャー (Rust 版: desktop/ringo/apps/web-launchers-rs/src/bin/google_maps.rs)。
{
  lib,
  stdenvNoCC,
  makeWrapper,
  makeDesktopItem,
  desktop-file-utils,
  chromium,
  localPackages,
  ...
}:

let
  desktopItem = makeDesktopItem {
    name = "org.nixos.GoogleMaps";
    desktopName = "地図";
    genericName = "Google マップ";
    comment = "Google マップ公式Web版を専用ウィンドウで開きます";
    exec = "google-maps";
    icon = "org.nixos.GoogleMaps";
    categories = [ "Network" "Maps" ];
    keywords = [ "地図" "Google Maps" ];
    # Wayland の Chromium は --class を無視し、--app の URL から app ID を作る。
    startupWMClass = "chrome-maps.google.com__-Default";
    startupNotify = true;
  };
in
stdenvNoCC.mkDerivation {
  pname = "nixos-google-maps-rs";
  version = "1.0.0";

  src = ../desktop/ringo/apps/google-maps;

  nativeBuildInputs = [
    makeWrapper
    desktop-file-utils
  ];

  dontBuild = true;
  doCheck = false;

  installPhase = ''
    runHook preInstall

    mkdir -p "$out/bin" "$out/share/nixos-google-maps"
    cp README.md "$out/share/nixos-google-maps/"

    makeWrapper "${localPackages.web-launchers-rs}/bin/google-maps-bin" "$out/bin/google-maps" \
      --set CHROMIUM_BIN "${chromium}/bin/chromium"

    mkdir -p "$out/share/applications"
    cp "${desktopItem}/share/applications/org.nixos.GoogleMaps.desktop" "$out/share/applications/"

    mkdir -p "$out/share/icons/hicolor/scalable/apps"
    cp icon.svg "$out/share/icons/hicolor/scalable/apps/org.nixos.GoogleMaps.svg"

    desktop-file-validate "$out/share/applications/org.nixos.GoogleMaps.desktop"

    runHook postInstall
  '';

  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    export HOME="$TMPDIR/home"
    export XDG_DATA_HOME="$TMPDIR/data"
    mkdir -p "$HOME" "$XDG_DATA_HOME"
    "$out/bin/google-maps" --print-command > cmd.json
    grep -q -- '--app=https://maps.google.com/?hl=ja' cmd.json
    grep -q -- "${chromium}/bin/chromium" cmd.json
    runHook postInstallCheck
  '';

  meta = {
    mainProgram = "google-maps";
    platforms = lib.platforms.linux;
    description = "Google マップ公式 Web アプリを専用 Chromium プロファイルで開く地図アプリ (Rust)";
  };

  passthru = {
    inherit chromium;
  };
}
