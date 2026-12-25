# ASRock B550M Steel Legend RGB 照明設定 (Rust 版: apps/steel-legend-rgb)。
{
  pkgs,
  lib,
  gtkWorkspaces,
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

  unwrapped = gtkWorkspaces.mkAppsGtkPackage {
    pname = "steel-legend-rgb-rs-unwrapped";
    version = "0.1.0";
    memberDir = "steel-legend-rgb";
    memberPackage = "steel-legend-rgb";
    fileset = [
      ../apps/steel-legend-rgb/Cargo.toml
      ../apps/steel-legend-rgb/src
    ];
  };
in
pkgs.stdenvNoCC.mkDerivation {
  pname = "steel-legend-rgb-rs";
  version = "0.1.0";
  dontUnpack = true;
  dontBuild = true;
  dontWrapGApps = true;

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
  ];

  installPhase = ''
    runHook preInstall
    mkdir -p "$out/bin" "$out/lib/udev/rules.d"
    install -Dm644 ${../apps/steel-legend-rgb/icon.svg} \
      "$out/share/icons/hicolor/scalable/apps/${appId}.svg"
    install -Dm644 ${desktop}/share/applications/${appId}.desktop \
      "$out/share/applications/${appId}.desktop"
    desktop-file-validate "$out/share/applications/${appId}.desktop"
    cat > "$out/lib/udev/rules.d/70-steel-legend-rgb.rules" <<'EOF'
SUBSYSTEM=="hidraw", ATTRS{idVendor}=="26ce", ATTRS{idProduct}=="01a2", TAG+="uaccess", MODE="0660"
EOF
    runHook postInstall
  '';

  preFixup = ''
    makeWrapper "${unwrapped}/bin/steel-legend-rgb-bin" "$out/bin/steel-legend-rgb" \
      --set-default DISABLE_LSFGVK 1 \
      --set-default DISABLE_LSFGVK_DUAL_GPU 1 \
      "''${gappsWrapperArgs[@]}"
    ln -s "${unwrapped}/bin/steel-legend-rgb-cli-bin" "$out/bin/steel-legend-rgb-cli"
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

  passthru = {
    tests = unwrapped.tests;
  };

  meta = {
    license = lib.licenses.gpl2Plus;
    description = "ASRock B550M Steel Legend RGB lighting control (Rust)";
    platforms = lib.platforms.linux;
    mainProgram = "steel-legend-rgb";
  };
}
