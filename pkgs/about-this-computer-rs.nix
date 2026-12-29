# このコンピュータについて (Rust 版: desktop/ringo/apps/gtk-apps-rs/crates/about-this-computer)。
{
  lib,
  localPackages,
  stdenvNoCC,
  makeWrapper,
  wrapGAppsHook4,
  desktop-file-utils,
  gtk4,
  libadwaita,
  glib,
  librsvg,
  libdrm,
  adwaita-icon-theme,
  hicolor-icon-theme,
  xvfb-run,
}:

let
  macosDesktop = localPackages.ringo-schemas;
  glassSchemaDir = "${macosDesktop}/share/gnome-shell/extensions/desktop@ringo.local/schemas";
  appId = "org.nixos.AboutThisComputer";
  amdgpuIds = "${libdrm}/share/libdrm/amdgpu.ids";
in
stdenvNoCC.mkDerivation {
  pname = "nixos-about-this-computer-rs";
  version = "1.2.0";
  dontUnpack = true;

  nativeBuildInputs = [
    makeWrapper
    wrapGAppsHook4
    desktop-file-utils
  ];

  buildInputs = [
    adwaita-icon-theme
    glib
    gtk4
    hicolor-icon-theme
    libadwaita
    librsvg
  ];

  dontBuild = true;
  dontWrapGApps = true;

  installPhase = ''
    runHook preInstall

    install -Dm644 ${../desktop/ringo/apps/about-this-computer}/${appId}.desktop \
      "$out/share/applications/${appId}.desktop"
    ${localPackages.ringo-tools-rs}/bin/ringo-tuigreet-theme-sync \
      --render-default-plymouth-logo "$out/share/icons/hicolor/512x512/apps/${appId}.png"

    desktop-file-validate "$out/share/applications/${appId}.desktop"
    test -f ${amdgpuIds}
    mkdir -p "$out/bin"

    runHook postInstall
  '';

  preFixup = ''
    makeWrapper ${localPackages.gtk-apps-rs.apps.about-this-computer}/bin/nixos-about-bin "$out/bin/nixos-about" \
      --set-default DISABLE_LSFGVK 1 \
      --set-default DISABLE_LSFGVK_DUAL_GPU 1 \
      --set-default NIXOS_ABOUT_AMDGPU_IDS ${amdgpuIds} \
      --set RINGO_DESKTOP_SCHEMA_DIR ${glassSchemaDir} \
      "''${gappsWrapperArgs[@]}"
  '';

  doInstallCheck = true;
  nativeInstallCheckInputs = [ xvfb-run ];
  installCheckPhase = ''
    runHook preInstallCheck
    export HOME="$TMPDIR"
    export XDG_CACHE_HOME="$TMPDIR"
    grep -aqF "RINGO_DESKTOP_SCHEMA_DIR=${glassSchemaDir}" "$out/bin/nixos-about"
    test -f ${glassSchemaDir}/gschemas.compiled
    xvfb-run -a env GDK_BACKEND=x11 GSK_RENDERER=cairo GTK_A11Y=none "$out/bin/nixos-about" --self-check
    "$out/bin/nixos-about" --print > /dev/null
    runHook postInstallCheck
  '';

  passthru = {
    tests = localPackages.gtk-apps-rs.apps.about-this-computer.tests or { };
  };

  meta = {
    description = "macOS-style About This Computer window for Ringo (Rust)";
    license = lib.licenses.mit;
    mainProgram = "nixos-about";
    platforms = lib.platforms.linux;
  };
}
