# Google カレンダー公式 Web アプリ ランチャー (Rust 版: desktop/ringo/apps/web-launchers-rs/src/bin/google_calendar.rs)。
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
    name = "org.nixos.GoogleCalendar";
    desktopName = "カレンダー";
    genericName = "Google カレンダー";
    comment = "Google カレンダー公式Web版を専用ウィンドウで開きます";
    exec = "google-calendar";
    icon = "org.nixos.GoogleCalendar";
    categories = [ "Office" "Calendar" ];
    keywords = [ "カレンダー" "Google Calendar" "予定" "スケジュール" ];
    # Wayland の Chromium は --class を無視し、--app の URL から app ID を作る。
    startupWMClass = "chrome-calendar.google.com__-Default";
    startupNotify = true;
  };
in
stdenvNoCC.mkDerivation {
  pname = "nixos-google-calendar-rs";
  version = "1.0.0";

  src = ../desktop/ringo/apps/google-calendar;

  nativeBuildInputs = [
    makeWrapper
    desktop-file-utils
  ];

  dontBuild = true;
  doCheck = false;

  installPhase = ''
    runHook preInstall

    mkdir -p "$out/bin" "$out/share/nixos-google-calendar"
    cp README.md "$out/share/nixos-google-calendar/"

    makeWrapper "${localPackages.web-launchers-rs}/bin/google-calendar-bin" "$out/bin/google-calendar" \
      --set CHROMIUM_BIN "${chromium}/bin/chromium"

    mkdir -p "$out/share/applications"
    cp "${desktopItem}/share/applications/org.nixos.GoogleCalendar.desktop" "$out/share/applications/"

    mkdir -p "$out/share/icons/hicolor/scalable/apps"
    cp icon.svg "$out/share/icons/hicolor/scalable/apps/org.nixos.GoogleCalendar.svg"

    desktop-file-validate "$out/share/applications/org.nixos.GoogleCalendar.desktop"

    runHook postInstall
  '';

  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    export HOME="$TMPDIR/home"
    export XDG_DATA_HOME="$TMPDIR/data"
    mkdir -p "$HOME" "$XDG_DATA_HOME"
    "$out/bin/google-calendar" --print-command > cmd.json
    grep -q -- '--app=https://calendar.google.com/?hl=ja' cmd.json
    grep -q -- "${chromium}/bin/chromium" cmd.json
    runHook postInstallCheck
  '';

  meta = {
    mainProgram = "google-calendar";
    platforms = lib.platforms.linux;
    description = "Google カレンダー公式 Web アプリを専用 Chromium プロファイルで開くカレンダーアプリ (Rust)";
  };

  passthru = {
    inherit chromium;
  };
}
