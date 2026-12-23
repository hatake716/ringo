# Google フォト公式 Web アプリ ランチャー (Rust 版: desktop/ringo/apps/web-launchers-rs/src/bin/google_photos.rs)。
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
    name = "org.nixos.GooglePhotos";
    desktopName = "写真";
    genericName = "Google フォト";
    comment = "Google フォト公式Web版を専用ウィンドウで開きます";
    exec = "google-photos";
    icon = "org.nixos.GooglePhotos";
    categories = [ "Graphics" "Photography" ];
    keywords = [ "写真" "Google Photos" ];
    # Wayland の Chromium は --class を無視し、--app の URL から app ID を作る。
    startupWMClass = "chrome-photos.google.com__login-Default";
    startupNotify = true;
  };
in
stdenvNoCC.mkDerivation {
  pname = "nixos-google-photos-rs";
  version = "1.1.0";

  src = ../desktop/ringo/apps/google-photos;

  nativeBuildInputs = [
    makeWrapper
    desktop-file-utils
  ];

  dontBuild = true;
  doCheck = false;

  installPhase = ''
    runHook preInstall

    mkdir -p "$out/bin" "$out/share/nixos-google-photos"
    cp README.md "$out/share/nixos-google-photos/"

    makeWrapper "${localPackages.web-launchers-rs}/bin/google-photos-bin" "$out/bin/google-photos" \
      --set CHROMIUM_BIN "${chromium}/bin/chromium"

    mkdir -p "$out/share/applications"
    cp "${desktopItem}/share/applications/org.nixos.GooglePhotos.desktop" "$out/share/applications/"

    mkdir -p "$out/share/icons/hicolor/scalable/apps"
    cp icon.svg "$out/share/icons/hicolor/scalable/apps/org.nixos.GooglePhotos.svg"

    desktop-file-validate "$out/share/applications/org.nixos.GooglePhotos.desktop"

    runHook postInstall
  '';

  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    export HOME="$TMPDIR/home"
    export XDG_DATA_HOME="$TMPDIR/data"
    mkdir -p "$HOME" "$XDG_DATA_HOME"
    "$out/bin/google-photos" --print-command > cmd.json
    grep -q -- '--app=https://photos.google.com/login' cmd.json
    grep -q -- "${chromium}/bin/chromium" cmd.json
    runHook postInstallCheck
  '';

  meta = {
    mainProgram = "google-photos";
    platforms = lib.platforms.linux;
    description = "Google フォト公式 Web アプリを専用 Chromium プロファイルで開く写真アプリ (Rust)";
  };

  passthru = {
    inherit chromium;
  };
}
