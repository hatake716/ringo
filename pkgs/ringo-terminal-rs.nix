# ringo-terminal — Ghostty-compatible pure-Rust terminal optimized for the Ringo desktop.
# Source: desktop/ringo/apps/ringo-terminal-rs (zero Zig / libghostty / libvte).
{
  lib,
  stdenvNoCC,
  rustPlatform,
  pkg-config,
  makeWrapper,
  wrapGAppsHook4,
  desktop-file-utils,
  adwaita-icon-theme,
  hicolor-icon-theme,
  glib,
  gtk4,
  libadwaita,
  gdk-pixbuf,
  pango,
  cairo,
  graphene,
  librsvg,
  xvfb-run,
  makeFontsConf,
  nerd-fonts,
  migu,
  glibcLocales,
  localPackages,
  ...
}:

let
  ringoSchemas = localPackages.ringo-schemas;
  glassSchemaDir = "${ringoSchemas}/share/gnome-shell/extensions/desktop@ringo.local/schemas";
  appId = "org.ringo.Terminal";
  assetsDir = ../desktop/ringo/apps/ringo-terminal-rs/assets;
  checkFontsConf = makeFontsConf {
    fontDirectories = [
      nerd-fonts.fira-mono
      migu
    ];
  };

  unwrapped = rustPlatform.buildRustPackage {
    pname = "ringo-terminal-rs-unwrapped";
    version = "0.1.0";

    src = lib.fileset.toSource {
      root = ../desktop/ringo;
      fileset = lib.fileset.difference
        (lib.fileset.unions [
          ../desktop/ringo/apps/ringo-terminal-rs
          ../desktop/ringo/shell/ringo-common
        ])
        (lib.fileset.unions [
          (lib.fileset.maybeMissing ../desktop/ringo/apps/ringo-terminal-rs/target)
          (lib.fileset.maybeMissing ../desktop/ringo/shell/ringo-common/target)
        ]);
    };
    sourceRoot = "source/apps/ringo-terminal-rs";

    cargoLock = {
      lockFile = ../desktop/ringo/apps/ringo-terminal-rs/Cargo.lock;
    };

    nativeBuildInputs = [
      pkg-config
    ];

    buildInputs = [
      adwaita-icon-theme
      hicolor-icon-theme
      glib
      gtk4
      libadwaita
      gdk-pixbuf
      pango
      cairo
      graphene
      librsvg
    ];

    env.CARGO_BUILD_RUSTFLAGS = "-C debuginfo=0";

    cargoBuildFlags = [ "--workspace" ];
    cargoTestFlags = [ "--workspace" ];

    doCheck = true;
    doInstallCheck = false;
  };
in
stdenvNoCC.mkDerivation {
  pname = "ringo-terminal-rs";
  version = "0.1.0";
  dontUnpack = true;
  dontBuild = true;
  dontWrapGApps = true;

  nativeBuildInputs = [
    makeWrapper
    wrapGAppsHook4
    desktop-file-utils
    librsvg
  ];

  buildInputs = [
    adwaita-icon-theme
    hicolor-icon-theme
    glib
    gtk4
    libadwaita
    gdk-pixbuf
    pango
    cairo
    graphene
    librsvg
  ];

  installPhase = ''
    runHook preInstall
    mkdir -p "$out/bin"

    install -Dm644 ${assetsDir}/${appId}.desktop \
      "$out/share/applications/${appId}.desktop"
    desktop-file-validate "$out/share/applications/${appId}.desktop"

    install -Dm644 ${assetsDir}/${appId}.svg \
      "$out/share/icons/hicolor/scalable/apps/${appId}.svg"

    for sz in 16 24 32 48 64 128 256 512; do
      mkdir -p "$out/share/icons/hicolor/''${sz}x''${sz}/apps"
      rsvg-convert -w "$sz" -h "$sz" ${assetsDir}/${appId}.svg \
        -o "$out/share/icons/hicolor/''${sz}x''${sz}/apps/${appId}.png"
    done

    mkdir -p "$out/share/ringo-terminal/shell-integration"
    cat > "$out/share/ringo-terminal/shell-integration/ringo.fish" <<'FISHEOF'
if status is-interactive
    function __ringo_osc7 --on-variable PWD
        printf '\033]7;file://%s%s\007' (hostname) (string escape --style=url -- "$PWD")
    end
    function __ringo_prompt_start --on-event fish_prompt
        set -l last_status $status
        printf '\033]133;D;%d\007\033]133;A\007' $last_status
    end
    function __ringo_preexec --on-event fish_preexec
        printf '\033]133;C\007'
    end
    __ringo_osc7
end
FISHEOF
    mkdir -p "$out/share/fish/vendor_conf.d"
    cat > "$out/share/fish/vendor_conf.d/ringo-terminal.fish" <<'FISHEOF'
if status is-interactive; and test "$TERM_PROGRAM" = "ringo-terminal"; and not set -q RINGO_FILES_TERMINAL
    function __ringo_osc7 --on-variable PWD
        printf '\033]7;file://%s%s\007' (hostname) (string escape --style=url -- "$PWD")
    end
    function __ringo_prompt_start --on-event fish_prompt
        set -l last_status $status
        printf '\033]133;D;%d\007\033]133;A\007' $last_status
    end
    function __ringo_preexec --on-event fish_preexec
        printf '\033]133;C\007'
    end
    __ringo_osc7
end
FISHEOF
    runHook postInstall
  '';

  preFixup = ''
    makeWrapper "${unwrapped}/bin/ringo-terminal" "$out/bin/ringo-terminal" \
      --set-default DISABLE_LSFGVK 1 \
      --set-default DISABLE_LSFGVK_DUAL_GPU 1 \
      --set RINGO_DESKTOP_SCHEMA_DIR ${glassSchemaDir} \
      --set RINGO_TERMINAL_RESOURCES_DIR "$out/share/ringo-terminal" \
      "''${gappsWrapperArgs[@]}"
  '';

  doInstallCheck = true;
  nativeInstallCheckInputs = [ xvfb-run ];
  installCheckPhase = ''
    runHook preInstallCheck
    export HOME="$TMPDIR/home"
    export XDG_CACHE_HOME="$TMPDIR/cache"
    export FONTCONFIG_FILE="${checkFontsConf}"
    export LOCALE_ARCHIVE="${glibcLocales}/lib/locale/locale-archive"
    mkdir -p "$HOME/.config" "$HOME/.local/state" "$XDG_CACHE_HOME"
    "$out/bin/ringo-terminal" --version
    "$out/bin/ringo-terminal" +version
    "$out/bin/ringo-terminal" +list-actions | grep -q 'copy_to_clipboard'
    "$out/bin/ringo-terminal" +list-actions | grep -q 'toggle_sidebar'
    "$out/bin/ringo-terminal" +list-themes | grep -q 'TokyoNight'
    "$out/bin/ringo-terminal" +validate-config
    xvfb-run -a env LANG=ja_JP.UTF-8 GDK_BACKEND=x11 GSK_RENDERER=cairo GTK_A11Y=none ADW_DISABLE_PORTAL=1 \
      sh -eu -c '"$1" --self-check; "$1" --smoke-test' _ "$out/bin/ringo-terminal"
    runHook postInstallCheck
  '';

  passthru = {
    tests = unwrapped.tests;
  };

  meta = {
    description = "Ghostty-compatible pure-Rust terminal optimized for the Ringo desktop";
    license = lib.licenses.mit;
    mainProgram = "ringo-terminal";
    platforms = lib.platforms.linux;
  };
}
