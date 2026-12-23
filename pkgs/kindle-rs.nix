# Web 版 Kindle ランチャー (Rust 版: desktop/ringo/apps/web-launchers-rs/src/bin/kindle.rs)。
# Chromium 拡張 (desktop/ringo/apps/kindle/extension) とその JS テストはそのまま維持・検証する。
{
  lib,
  stdenvNoCC,
  makeWrapper,
  makeDesktopItem,
  desktop-file-utils,
  nodejs,
  chromium,
  localPackages,
  ...
}:

let
  desktopItem = makeDesktopItem {
    name = "org.nixos.Kindle";
    desktopName = "Kindle";
    genericName = "Amazon Kindle";
    comment = "Kindle の Web 版を専用ウィンドウで開きます";
    exec = "kindle";
    icon = "org.nixos.Kindle";
    categories = [ "Office" "Literature" ];
    keywords = [ "Kindle" "本" "読書" "Amazon" ];
    # Wayland の Chromium は --class を無視し、--app の URL から app ID を作る。
    startupWMClass = "chrome-read.amazon.co.jp__-Default";
    startupNotify = true;
  };
in
stdenvNoCC.mkDerivation {
  pname = "nixos-kindle-rs";
  version = "1.1.0";

  src = ../desktop/ringo/apps/kindle;

  nativeBuildInputs = [
    makeWrapper
    desktop-file-utils
    nodejs
  ];

  dontBuild = true;
  doCheck = true;

  checkPhase = ''
    runHook preCheck

    for js in extension/*.js; do
      node --check "$js"
    done
    for test in tests/*.test.js; do
      node --test "$test"
    done

    runHook postCheck
  '';

  installPhase = ''
    runHook preInstall

    mkdir -p "$out/bin" "$out/share/nixos-kindle"
    cp README.md "$out/share/nixos-kindle/"
    cp -r extension "$out/share/nixos-kindle/extension"
    test -f "$out/share/nixos-kindle/extension/manifest.json"

    makeWrapper "${localPackages.web-launchers-rs}/bin/kindle-bin" "$out/bin/kindle" \
      --set CHROMIUM_BIN "${chromium}/bin/chromium" \
      --set KINDLE_EXTENSION_DIR "$out/share/nixos-kindle/extension"

    mkdir -p "$out/share/applications"
    cp "${desktopItem}/share/applications/org.nixos.Kindle.desktop" "$out/share/applications/"

    mkdir -p "$out/share/icons/hicolor/scalable/apps"
    cp icon.svg "$out/share/icons/hicolor/scalable/apps/org.nixos.Kindle.svg"

    desktop-file-validate "$out/share/applications/org.nixos.Kindle.desktop"

    runHook postInstall
  '';

  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    export HOME="$TMPDIR/home"
    mkdir -p "$HOME"
    "$out/bin/kindle" --print-command > cmd.json
    grep -q -- '--app=https://read.amazon.co.jp' cmd.json
    grep -q -- "${chromium}/bin/chromium" cmd.json
    grep -q -- "--load-extension=$out/share/nixos-kindle/extension" cmd.json
    runHook postInstallCheck
  '';

  meta = {
    mainProgram = "kindle";
    platforms = lib.platforms.linux;
    description = "Kindle for Web（amazon.co.jp）を専用 Chromium プロファイルで開く読書アプリ (Rust)";
  };

  passthru = {
    inherit chromium;
  };
}
