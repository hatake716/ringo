# ASRock B550M Steel Legend RGB 照明設定 (Rust 版: apps/steel-legend-rgb)。
{
  pkgs,
  lib,
  rustPlatform,
  ...
}:

let
  appId = "io.github.hatake716.SteelLegendRGB";
  desktop = pkgs.makeDesktopItem {
    name = appId;
    desktopName = "Steel Legend ライティング";
    comment = "ASRock B550M Steel Legend の照明を設定";
    exec = "steel-legend-rgb";
    icon = appId;
    categories = [ "Settings" "HardwareSettings" ];
    terminal = false;
    startupNotify = true;
    startupWMClass = appId;
  };
in
rustPlatform.buildRustPackage {
  pname = "steel-legend-rgb-rs";
  version = "0.1.0";
  src = lib.cleanSourceWith {
    src = ../apps/steel-legend-rgb;
    filter = path: type:
      let
        base = builtins.baseNameOf path;
      in
      base != "target" && lib.cleanSourceFilter path type;
  };

  cargoLock = {
    lockFile = ../apps/steel-legend-rgb/Cargo.lock;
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
    install -Dm644 ${../apps/steel-legend-rgb/icon.svg} \
      "$out/share/icons/hicolor/scalable/apps/${appId}.svg"
    install -Dm644 ${desktop}/share/applications/${appId}.desktop \
      "$out/share/applications/${appId}.desktop"
    desktop-file-validate "$out/share/applications/${appId}.desktop"
    cat > "$out/lib/udev/rules.d/70-steel-legend-rgb.rules" <<'EOF'
SUBSYSTEM=="hidraw", ATTRS{idVendor}=="26ce", ATTRS{idProduct}=="01a2", TAG+="uaccess", MODE="0660"
EOF
  '';

  preFixup = ''
    makeWrapper "$out/bin/steel-legend-rgb-bin" "$out/bin/steel-legend-rgb" \
      --set-default DISABLE_LSFGVK 1 \
      --set-default DISABLE_LSFGVK_DUAL_GPU 1 \
      "''${gappsWrapperArgs[@]}"
    mv "$out/bin/steel-legend-rgb-cli-bin" "$out/bin/steel-legend-rgb-cli"
  '';

  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    test -x "$out/bin/steel-legend-rgb"
    test -x "$out/bin/steel-legend-rgb-cli"
    "$out/bin/steel-legend-rgb" --help > /dev/null
    "$out/bin/steel-legend-rgb-cli" --help > /dev/null
    test -f "$out/lib/udev/rules.d/70-steel-legend-rgb.rules"
    runHook postInstallCheck
  '';

  meta = {
    license = lib.licenses.gpl2Plus;
    description = "ASRock B550M Steel Legend RGB lighting control (Rust)";
    platforms = lib.platforms.linux;
    mainProgram = "steel-legend-rgb";
  };
}
