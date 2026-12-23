# ELECOM IST PLUS マウス設定 (Rust 版: apps/elecom-mouse)。
{
  pkgs,
  lib,
  rustPlatform,
  ...
}:

let
  appId = "io.github.hatake716.ElecomMouse";
  desktop = pkgs.makeDesktopItem {
    name = appId;
    desktopName = "ELECOM マウス設定";
    comment = "IST PLUS の DPI・ボタン・プロファイル設定";
    exec = "elecom-mouse";
    icon = appId;
    categories = [ "Settings" "HardwareSettings" ];
    terminal = false;
    startupNotify = true;
    startupWMClass = appId;
  };
in
rustPlatform.buildRustPackage {
  pname = "elecom-mouse-rs";
  version = "0.1.0";
  src = lib.cleanSourceWith {
    src = ../apps/elecom-mouse;
    filter = path: type:
      let
        base = builtins.baseNameOf path;
      in
      base != "target" && lib.cleanSourceFilter path type;
  };

  cargoLock = {
    lockFile = ../apps/elecom-mouse/Cargo.lock;
  };

  nativeBuildInputs = [
    pkgs.pkg-config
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
  ];

  env.CARGO_BUILD_RUSTFLAGS = "-C debuginfo=0";

  dontWrapGApps = true;
  doCheck = true;

  postInstall = ''
    mkdir -p "$out/lib/udev/rules.d"
    install -Dm644 ${../apps/elecom-mouse/icon.svg} \
      "$out/share/icons/hicolor/scalable/apps/${appId}.svg"
    install -Dm644 ${desktop}/share/applications/${appId}.desktop \
      "$out/share/applications/${appId}.desktop"
    desktop-file-validate "$out/share/applications/${appId}.desktop"
    cat > "$out/lib/udev/rules.d/70-elecom-mouse.rules" <<'EOF'
SUBSYSTEM=="hidraw", ATTRS{idVendor}=="056e", ATTRS{idProduct}=="10ff", ENV{ELECOM_MOUSE_RECEIVER}="1"
SUBSYSTEM=="hidraw", ENV{ELECOM_MOUSE_RECEIVER}=="1", ATTRS{bInterfaceNumber}=="03", TAG+="uaccess", MODE="0660"
EOF
  '';

  preFixup = ''
    makeWrapper "$out/bin/elecom-mouse-bin" "$out/bin/elecom-mouse" \
      --set-default DISABLE_LSFGVK 1 \
      --set-default DISABLE_LSFGVK_DUAL_GPU 1 \
      "''${gappsWrapperArgs[@]}"
    mv "$out/bin/elecom-mouse-cli-bin" "$out/bin/elecom-mouse-cli"
  '';

  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    test -x "$out/bin/elecom-mouse"
    test -x "$out/bin/elecom-mouse-cli"
    "$out/bin/elecom-mouse" --help > /dev/null
    "$out/bin/elecom-mouse-cli" --help > /dev/null
    test -f "$out/lib/udev/rules.d/70-elecom-mouse.rules"
    runHook postInstallCheck
  '';

  meta = {
    description = "ELECOM IST PLUS のマウス設定 (Rust)";
    platforms = lib.platforms.linux;
    mainProgram = "elecom-mouse";
  };
}
