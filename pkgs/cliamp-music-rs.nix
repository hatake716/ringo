# ミュージック (cliamp-music) の Rust 版。
#
# 本体は desktop/ringo/apps/music-rs (GTK4 + libadwaita + Rust)。
# 再生そのものは常駐している cliamp が行い、このアプリは IPC
# (~/.config/cliamp/cliamp.sock) を通して操作する。
{
  lib,
  stdenvNoCC,
  rustPlatform,
  runCommand,
  pkg-config,
  makeWrapper,
  wrapGAppsHook4,
  desktop-file-utils,
  gtk4,
  libadwaita,
  glib,
  gdk-pixbuf,
  librsvg,
  webp-pixbuf-loader,
  libjxl,
  adwaita-icon-theme,
  hicolor-icon-theme,
  localPackages,
  ...
}:

let
  appId = "org.nixos.Music";
  macosDesktop = localPackages.ringo-schemas;
  glassSchemaDir = "${macosDesktop}/share/gnome-shell/extensions/desktop@ringo.local/schemas";
  assetsDir = ../desktop/ringo/apps/music-rs/assets;

  # gdk-pixbuf の読み込み口の一覧 (GDK_PIXBUF_MODULE_FILE)。
  # wrapGAppsHook4 は librsvg の loaders.cache のみを --set するため、
  # WebP や JXL を含む一覧を合成して gappsWrapperArgs の後に上書きする。
  pixbufLoaders = runCommand "cliamp-music-rs-pixbuf-loaders.cache" { } ''
    cat ${librsvg}/${gdk-pixbuf.binaryDir}/loaders.cache \
        ${webp-pixbuf-loader}/${gdk-pixbuf.binaryDir}/webp-loaders.cache \
        ${libjxl}/${gdk-pixbuf.binaryDir}/jxl-loaders.cache > "$out"
    grep -q svg "$out" && grep -q webp "$out"
  '';

  unwrapped = rustPlatform.buildRustPackage {
    pname = "cliamp-music-rs-unwrapped";
    version = "0.1.0";
    src = lib.cleanSourceWith {
      src = ../desktop/ringo/apps/music-rs;
      filter = path: type:
        let
          base = builtins.baseNameOf path;
        in
        base != "target" && lib.cleanSourceFilter path type;
    };

    cargoLock = {
      lockFile = ../desktop/ringo/apps/music-rs/Cargo.lock;
    };

    nativeBuildInputs = [
      pkg-config
    ];

    buildInputs = [
      adwaita-icon-theme
      gdk-pixbuf
      glib
      gtk4
      hicolor-icon-theme
      libadwaita
      librsvg
    ];

    env.CARGO_BUILD_RUSTFLAGS = "-C debuginfo=0";

    doCheck = true;
    doInstallCheck = false;
  };
in
stdenvNoCC.mkDerivation {
  pname = "cliamp-music-rs";
  version = "0.1.0";
  dontUnpack = true;
  dontBuild = true;
  dontWrapGApps = true;

  nativeBuildInputs = [
    makeWrapper
    wrapGAppsHook4
    desktop-file-utils
  ];

  buildInputs = [
    adwaita-icon-theme
    gdk-pixbuf
    glib
    gtk4
    hicolor-icon-theme
    libadwaita
    librsvg
  ];

  installPhase = ''
    runHook preInstall
    mkdir -p "$out/bin" "$out/share/icons"
    install -Dm644 ${assetsDir}/data/${appId}.desktop \
      "$out/share/applications/${appId}.desktop"
    cp -r ${assetsDir}/icons/hicolor "$out/share/icons/"

    test -f "$out/share/applications/${appId}.desktop"
    test -f "$out/share/icons/hicolor/scalable/apps/${appId}.svg"
    desktop-file-validate "$out/share/applications/${appId}.desktop"
    runHook postInstall
  '';

  # gappsWrapperArgs の後の --set が勝つ (librsvg だけの一覧を、WebP も読める一覧に替える)
  preFixup = ''
    makeWrapper "${unwrapped}/bin/cliamp-music-rs" "$out/bin/cliamp-music" \
      "''${gappsWrapperArgs[@]}" \
      --set GDK_PIXBUF_MODULE_FILE ${pixbufLoaders} \
      --set RINGO_DESKTOP_SCHEMA_DIR ${glassSchemaDir} \
      --set CLIAMP_MUSIC_ICONS_DIR "$out/share/icons"
  '';

  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    export HOME="$TMPDIR/home"
    mkdir -p "$HOME"
    export XDG_CACHE_HOME="$TMPDIR/cache" XDG_STATE_HOME="$TMPDIR/state"
    export CLIAMP_MUSIC_REQUIRE_WEBP=1
    unset DISPLAY WAYLAND_DISPLAY

    test -x "$out/bin/cliamp-music"
    grep -aqF "RINGO_DESKTOP_SCHEMA_DIR=${glassSchemaDir}" "$out/bin/cliamp-music"
    grep -aqF "GDK_PIXBUF_MODULE_FILE=${pixbufLoaders}" "$out/bin/cliamp-music"
    "$out/bin/cliamp-music" --self-check
    runHook postInstallCheck
  '';

  passthru = {
    inherit pixbufLoaders;
    tests = unwrapped.tests;
  };

  meta = {
    description = "macOS 27 Music-style GTK frontend for cliamp (Rust)";
    license = lib.licenses.mit;
    mainProgram = "cliamp-music";
    platforms = lib.platforms.linux;
  };
}
