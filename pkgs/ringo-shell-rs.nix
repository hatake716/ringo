# Pure-Rust Smithay 0.7 Wayland compositor + GTK4 layer-shell desktop chrome for Ringo.
{
  lib,
  stdenvNoCC,
  fastCrane,
  pkg-config,
  gettext,
  wrapGAppsHook4,
  makeWrapper,
  patchelf,
  wayland,
  wayland-protocols,
  libinput,
  libxkbcommon,
  seatd,
  systemd,
  libgbm,
  libdrm,
  mesa,
  libGL,
  linux-pam,
  udev,
  glib,
  pango,
  cairo,
  graphene,
  gdk-pixbuf,
  gtk4,
  gtk4-layer-shell,
  libsoup_3,
  fontconfig,
  freetype,
  dbus,
  wireplumber,
  xwayland,
  polkit,
  dconf,
  librsvg,
  mimalloc,
  curl,
  zip,
  unzip,
  gnutar,
  ...
}:

let
  runtimeLibs = [
    libGL
    mesa
    libgbm
    libdrm
    wayland
    libxkbcommon
    libinput
    seatd
    systemd
    udev
  ];

  shellDepsSrc = lib.cleanSourceWith {
    src = ../desktop/ringo;
    name = "source";
    filter = path: type:
      let
        base = builtins.baseNameOf path;
        rel = lib.removePrefix (toString ../desktop/ringo + "/") (toString path);
      in
      base != "target"
      && lib.cleanSourceFilter path type
      && (
        rel == "shell"
        || rel == "extensions"
        || lib.hasPrefix "shell/ringo-shell-rs" rel
        || lib.hasPrefix "shell/ringo-common" rel
        || lib.hasPrefix "extensions/ringo-dock-rs" rel
        || lib.hasPrefix "extensions/ringo-liquid-glass-rs" rel
        || lib.hasPrefix "extensions/ringo-menu-bar-rs" rel
        || lib.hasPrefix "extensions/ringo-global-menu-rs" rel
        || lib.hasPrefix "extensions/ringo-notch-rs" rel
      );
  };

  shellBuildInputs = [
    wayland
    wayland-protocols
    libinput
    libxkbcommon
    seatd
    systemd
    libgbm
    libdrm
    mesa
    libGL
    linux-pam
    udev
    glib
    pango
    cairo
    graphene
    gdk-pixbuf
    librsvg
    gtk4
    gtk4-layer-shell
    libsoup_3
    fontconfig
    freetype
    dbus
  ];

  shellCargoLock = ../desktop/ringo/shell/ringo-shell-rs/Cargo.lock;
  shellTargetsExclude = lib.fileset.unions [
    (lib.fileset.maybeMissing ../desktop/ringo/shell/ringo-shell-rs/target)
    (lib.fileset.maybeMissing ../desktop/ringo/shell/ringo-common/target)
  ];

  shellDummySrc =
    if fastCrane.hasCrane then
      fastCrane.craneLib.mkDummySrc {
        src = shellDepsSrc;
        cargoLock = shellCargoLock;
      }
    else
      null;

  shellArtifacts =
    if fastCrane.hasCrane then
      fastCrane.craneLib.buildDepsOnly {
        pname = "ringo-shell-rs-deps";
        version = "0.1.0";
        dummySrc = shellDummySrc;
        cargoTomlContents = ''
          [package]
          name = "ringo-shell-rs-deps"
          version = "0.1.0"
        '';
        sourceRoot = "source/shell/ringo-shell-rs";
        cargoLock = shellCargoLock;
        cargoVendorDir = fastCrane.craneLib.vendorCargoDeps {
          cargoLock = shellCargoLock;
        };
        cargoExtraArgs = "--locked --workspace";
        nativeBuildInputs = [ pkg-config ];
        buildInputs = shellBuildInputs;
        doCheck = false;
        installCargoArtifactsMode = "use-symlink";
        env = fastCrane.defaultFastRustEnv;
      }
    else
      null;

  fullRealSrc = lib.fileset.toSource {
    root = ../desktop/ringo;
    fileset = lib.fileset.difference
      (lib.fileset.unions [
        ../desktop/ringo/shell/ringo-shell-rs
        ../desktop/ringo/shell/ringo-common
        ../desktop/ringo/extensions/ringo-dock-rs/Cargo.toml
        ../desktop/ringo/extensions/ringo-dock-rs/crates/dock-core
        ../desktop/ringo/extensions/ringo-liquid-glass-rs/Cargo.toml
        ../desktop/ringo/extensions/ringo-liquid-glass-rs/crates/lg-core
        ../desktop/ringo/extensions/ringo-menu-bar-rs/Cargo.toml
        ../desktop/ringo/extensions/ringo-menu-bar-rs/crates/menubar-core
        ../desktop/ringo/extensions/ringo-global-menu-rs/Cargo.toml
        ../desktop/ringo/extensions/ringo-global-menu-rs/crates/global-menu-core
        ../desktop/ringo/extensions/ringo-notch-rs/Cargo.toml
        ../desktop/ringo/extensions/ringo-notch-rs/crates/notchnux-core
      ])
      shellTargetsExclude;
  };

  compRealSrc = lib.fileset.toSource {
    root = ../desktop/ringo;
    fileset = lib.fileset.difference
      (lib.fileset.unions [
        ../desktop/ringo/shell/ringo-shell-rs/Cargo.toml
        ../desktop/ringo/shell/ringo-shell-rs/crates/ringo-ipc
        ../desktop/ringo/shell/ringo-shell-rs/crates/ringo-comp
        ../desktop/ringo/shell/ringo-common
      ])
      shellTargetsExclude;
  };

  uiRealSrc = lib.fileset.toSource {
    root = ../desktop/ringo;
    fileset = lib.fileset.difference
      (lib.fileset.unions [
        ../desktop/ringo/shell/ringo-shell-rs/Cargo.toml
        ../desktop/ringo/shell/ringo-shell-rs/crates/ringo-ipc
        ../desktop/ringo/shell/ringo-shell-rs/crates/ringo-ui
        ../desktop/ringo/shell/ringo-common
        ../desktop/ringo/extensions/ringo-dock-rs/Cargo.toml
        ../desktop/ringo/extensions/ringo-dock-rs/crates/dock-core
        ../desktop/ringo/extensions/ringo-liquid-glass-rs/Cargo.toml
        ../desktop/ringo/extensions/ringo-liquid-glass-rs/crates/lg-core
        ../desktop/ringo/extensions/ringo-menu-bar-rs/Cargo.toml
        ../desktop/ringo/extensions/ringo-menu-bar-rs/crates/menubar-core
        ../desktop/ringo/extensions/ringo-global-menu-rs/Cargo.toml
        ../desktop/ringo/extensions/ringo-global-menu-rs/crates/global-menu-core
        ../desktop/ringo/extensions/ringo-notch-rs/Cargo.toml
        ../desktop/ringo/extensions/ringo-notch-rs/crates/notchnux-core
      ])
      shellTargetsExclude;
  };

  fullUnwrappedFallback = fastCrane.mkFastPackage {
    pname = "ringo-shell-rs-unwrapped";
    version = "0.1.0";
    depsSrc = shellDepsSrc;
    src = fullRealSrc;
    sourceRoot = "source/shell/ringo-shell-rs";
    cargoLock = shellCargoLock;
    nativeBuildInputs = [ pkg-config patchelf ];
    buildInputs = shellBuildInputs;
    cargoExtraArgs = "--locked --workspace";
    cargoTestExtraArgs = "--locked --lib --bins";
    postFixup = ''
      oldRpath=$(patchelf --print-rpath "$out/bin/ringo-shell")
      patchelf --set-rpath "/run/opengl-driver/lib:${lib.makeLibraryPath runtimeLibs}''${oldRpath:+:$oldRpath}" \
        "$out/bin/ringo-shell"
    '';
    doInstallCheck = false;
  };

  compUnwrapped =
    if fastCrane.hasCrane then
      fastCrane.mkFastPackage {
        pname = "ringo-shell-comp-unwrapped";
        version = "0.1.0";
        src = fastCrane.mkMemberSrc {
          dummySrc = shellDummySrc;
          realSrc = compRealSrc;
          overlaySubdirs = [
            "shell/ringo-shell-rs/Cargo.toml"
            "shell/ringo-shell-rs/crates/ringo-ipc"
            "shell/ringo-shell-rs/crates/ringo-comp"
            "shell/ringo-common"
          ];
        };
        cargoArtifacts = shellArtifacts;
        sourceRoot = "source/shell/ringo-shell-rs";
        cargoLock = shellCargoLock;
        nativeBuildInputs = [ pkg-config patchelf ];
        buildInputs = shellBuildInputs;
        cargoExtraArgs = "--locked -p ringo-comp";
        cargoTestExtraArgs = "--locked -p ringo-comp --bins";
        postFixup = ''
          oldRpath=$(patchelf --print-rpath "$out/bin/ringo-shell")
          patchelf --set-rpath "/run/opengl-driver/lib:${lib.makeLibraryPath runtimeLibs}''${oldRpath:+:$oldRpath}" \
            "$out/bin/ringo-shell"
        '';
        doInstallCheck = false;
      }
    else
      fullUnwrappedFallback;

  uiUnwrapped =
    if fastCrane.hasCrane then
      fastCrane.mkFastPackage {
        pname = "ringo-shell-ui-unwrapped";
        version = "0.1.0";
        src = fastCrane.mkMemberSrc {
          dummySrc = shellDummySrc;
          realSrc = uiRealSrc;
          overlaySubdirs = [
            "shell/ringo-shell-rs/Cargo.toml"
            "shell/ringo-shell-rs/crates/ringo-ipc"
            "shell/ringo-shell-rs/crates/ringo-ui"
            "shell/ringo-common"
            "extensions/ringo-dock-rs/Cargo.toml"
            "extensions/ringo-dock-rs/crates/dock-core"
            "extensions/ringo-liquid-glass-rs/Cargo.toml"
            "extensions/ringo-liquid-glass-rs/crates/lg-core"
            "extensions/ringo-menu-bar-rs/Cargo.toml"
            "extensions/ringo-menu-bar-rs/crates/menubar-core"
            "extensions/ringo-global-menu-rs/Cargo.toml"
            "extensions/ringo-global-menu-rs/crates/global-menu-core"
            "extensions/ringo-notch-rs/Cargo.toml"
            "extensions/ringo-notch-rs/crates/notchnux-core"
          ];
        };
        cargoArtifacts = shellArtifacts;
        sourceRoot = "source/shell/ringo-shell-rs";
        cargoLock = shellCargoLock;
        nativeBuildInputs = [ pkg-config ];
        buildInputs = shellBuildInputs;
        cargoExtraArgs = "--locked -p ringo-ui";
        cargoTestExtraArgs = "--locked -p ringo-ui --bins";
        doInstallCheck = false;
      }
    else
      fullUnwrappedFallback;
in
stdenvNoCC.mkDerivation {
  pname = "ringo-shell-rs";
  version = "0.1.0";
  dontUnpack = true;
  dontBuild = true;
  dontWrapGApps = true;

  nativeBuildInputs = [
    gettext
    wrapGAppsHook4
    makeWrapper
  ];

  buildInputs = [
    wayland
    wayland-protocols
    libinput
    libxkbcommon
    seatd
    systemd
    libgbm
    libdrm
    mesa
    libGL
    linux-pam
    udev
    glib
    pango
    cairo
    graphene
    gdk-pixbuf
    librsvg
    gtk4
    gtk4-layer-shell
    libsoup_3
    fontconfig
    freetype
    dbus
  ];

  installPhase = ''
    runHook preInstall
    mkdir -p "$out/bin" "$out/lib/systemd/user" "$out/share/locale/ja/LC_MESSAGES" "$out/share/wayland-sessions"
    msgfmt --check -o "$out/share/locale/ja/LC_MESSAGES/notchnux.mo" \
      ${../desktop/ringo/ui/ja/notch.po}

    cat > "$out/bin/ringo-session" <<'EOF'
    #!/usr/bin/env bash
    set -u

    SYSTEMCTL="${systemd}/bin/systemctl"
    DBUS_UPDATE_ENV="${dbus}/bin/dbus-update-activation-environment"

    env_vars=(
      PATH
      XDG_SESSION_TYPE
      XDG_CURRENT_DESKTOP
      XDG_SESSION_DESKTOP
      XDG_DATA_DIRS
      XDG_CONFIG_DIRS
      NIX_GSETTINGS_OVERRIDES_DIR
      LANG
      LANGUAGE
      LC_ADDRESS
      LC_IDENTIFICATION
      LC_MEASUREMENT
      LC_MONETARY
      LC_NAME
      LC_NUMERIC
      LC_PAPER
      LC_TELEPHONE
      LC_TIME
      GTK_IM_MODULE
      QT_IM_MODULE
      XMODIFIERS
      NIXOS_OZONE_WL
      AMD_VULKAN_ICD
      LIBVA_DRIVER_NAME
      FREETYPE_PROPERTIES
      GSK_RENDERER
      MESA_SHADER_CACHE_MAX_SIZE
    )

    present_vars=()
    for var in "''${env_vars[@]}"; do
      if [ -n "''${!var+x}" ]; then
        present_vars+=("$var")
      fi
    done

    if [ "''${#present_vars[@]}" -gt 0 ]; then
      "$SYSTEMCTL" --user import-environment "''${present_vars[@]}" 2>/dev/null || true
      dbus_pairs=()
      for var in "''${present_vars[@]}"; do
        dbus_pairs+=("$var=''${!var}")
      done
      "$DBUS_UPDATE_ENV" --systemd "''${dbus_pairs[@]}" 2>/dev/null || true
    fi

    cleanup() {
      "$SYSTEMCTL" --user stop --no-block \
        org.ringo.Shell@user.service \
        ringo-session.target \
        xdg-desktop-autostart.target \
        graphical-session.target \
        graphical-session-pre.target 2>/dev/null || true
      "$SYSTEMCTL" --user unset-environment \
        WAYLAND_DISPLAY \
        DISPLAY \
        XAUTHORITY \
        XDG_SESSION_TYPE \
        XDG_CURRENT_DESKTOP \
        XDG_SESSION_DESKTOP 2>/dev/null || true
    }
    trap cleanup EXIT INT TERM HUP

    "$SYSTEMCTL" --user reset-failed org.ringo.Shell@user.service 2>/dev/null || true
    "$SYSTEMCTL" --user start --wait org.ringo.Shell@user.service
    EOF
    chmod 0755 "$out/bin/ringo-session"

    cat > "$out/lib/systemd/user/org.ringo.Shell@user.service" <<EOF
    [Unit]
    Description=Ringo Shell (Rust/Smithay)
    CollectMode=inactive-or-failed
    Wants=graphical-session-pre.target ringo-session.target
    After=graphical-session-pre.target
    Before=graphical-session.target ringo-session.target xdg-desktop-autostart.target
    PartOf=graphical-session.target
    AssertEnvironment=XDG_SESSION_TYPE=wayland

    [Service]
    Slice=session.slice
    Type=notify
    ExecStart=$out/bin/ringo-shell --mode=user
    Nice=-10
    IOSchedulingClass=best-effort
    IOSchedulingPriority=0
    SuccessExitStatus=1
    ExecStopPost=-${systemd}/bin/systemctl --user unset-environment GNOME_SETUP_DISPLAY WAYLAND_DISPLAY DISPLAY XAUTHORITY
    Restart=no
    TimeoutStopSec=5
    OOMScoreAdjust=-1000
    ManagedOOMPreference=avoid
    EOF

    cat > "$out/lib/systemd/user/ringo-session.target" <<EOF
    [Unit]
    Description=Ringo Desktop Session
    BindsTo=org.ringo.Shell@user.service
    BindsTo=graphical-session.target
    Wants=graphical-session-pre.target xdg-desktop-autostart.target
    After=graphical-session-pre.target org.ringo.Shell@user.service graphical-session.target
    Before=xdg-desktop-autostart.target
    EOF

    cat > "$out/share/wayland-sessions/ringo.desktop" <<EOF
    [Desktop Entry]
    Name=Ringo
    Name[ja]=Ringo
    Comment=This session logs you into Ringo
    Comment[ja]=このセッションで Ringo にログインします
    Exec=$out/bin/ringo-session
    TryExec=$out/bin/ringo-session
    Type=Application
    DesktopNames=Ringo
    EOF

    install -Dm644 /dev/stdin "$out/share/xdg-desktop-portal/portals/ringo.portal" <<'PORTALEOF'
    [portal]
    DBusName=org.freedesktop.impl.portal.desktop.ringo
    Interfaces=org.freedesktop.impl.portal.Background;
    UseIn=ringo;gnome
    PORTALEOF
    runHook postInstall
  '';

  preFixup = ''
    makeWrapper "${uiUnwrapped}/bin/ringo-shell-ui" "$out/bin/ringo-shell-ui" \
      --set-default DISABLE_LSFGVK 1 \
      --set-default DISABLE_LSFGVK_DUAL_GPU 1 \
      --prefix LD_PRELOAD : "${mimalloc}/lib/libmimalloc.so" \
      --set-default MIMALLOC_PURGE_DELAY 100 \
      --set-default MIMALLOC_PURGE_DECOMMITS 1 \
      --set-default MALLOC_MMAP_THRESHOLD_ 131072 \
      --set-default MALLOC_TRIM_THRESHOLD_ 131072 \
      --set-default MALLOC_ARENA_MAX 2 \
      --set-default RINGO_NOTCH_LOCALE_DIR "$out/share/locale" \
      --suffix PATH : "${lib.makeBinPath [ glib wireplumber dconf systemd dbus curl zip unzip gnutar ]}" \
      "''${gappsWrapperArgs[@]}"
    makeWrapper "${compUnwrapped}/bin/ringo-shell" "$out/bin/ringo-shell" \
      --prefix LD_PRELOAD : "${mimalloc}/lib/libmimalloc.so" \
      --set-default MIMALLOC_PURGE_DELAY 100 \
      --set-default MIMALLOC_PURGE_DECOMMITS 1 \
      --set-default MALLOC_MMAP_THRESHOLD_ 131072 \
      --set-default MALLOC_TRIM_THRESHOLD_ 131072 \
      --set-default MALLOC_ARENA_MAX 2 \
      --set-default XWAYLAND_BIN "${lib.getExe xwayland}" \
      --set-default RINGO_SHELL_UI_BIN "$out/bin/ringo-shell-ui" \
      --prefix PATH : "${lib.makeBinPath [ systemd dbus wireplumber xwayland polkit dconf ]}"
  '';

  doInstallCheck = true;
  nativeInstallCheckInputs = [ patchelf ];
  installCheckPhase = ''
    runHook preInstallCheck
    rpath=$(patchelf --print-rpath "${compUnwrapped}/bin/ringo-shell")
    echo "$rpath" | grep -q '/run/opengl-driver/lib'
    test -e "${lib.getLib libGL}/lib/libEGL.so.1"
    test -e "${lib.getLib libGL}/lib/libGLESv2.so.2"
    echo "$rpath" | grep -Fq "${lib.getLib libGL}/lib"
    "$out/bin/ringo-shell" --version
    "$out/bin/ringo-shell" --self-check
    "$out/bin/ringo-shell-ui" --version
    "$out/bin/ringo-shell-ui" --self-check
    test -f "$out/share/locale/ja/LC_MESSAGES/notchnux.mo"
    ! test -e "$out/bin/ringo-notch-prefs"
    ! test -e "$out/share/applications/org.ringo.NotchPrefs.desktop"
    ! "$out/bin/ringo-shell-ui" --help | grep -q -- '--notch-prefs'
    test -x "$out/bin/ringo-session"
    bash -n "$out/bin/ringo-session"
    test -f "$out/lib/systemd/user/ringo-session.target"
    test -f "$out/lib/systemd/user/org.ringo.Shell@user.service"
    test -f "$out/share/wayland-sessions/ringo.desktop"
    test -f "$out/share/xdg-desktop-portal/portals/ringo.portal"
    grep -q 'org\.freedesktop\.impl\.portal\.Background' "$out/share/xdg-desktop-portal/portals/ringo.portal"
    ! grep -q 'gnome-session' \
      "$out/bin/ringo-session" \
      "$out/lib/systemd/user/org.ringo.Shell@user.service" \
      "$out/lib/systemd/user/ringo-session.target" \
      "$out/share/wayland-sessions/ringo.desktop"
    runHook postInstallCheck
  '';

  passthru = {
    providedSessions = [ "ringo" ];
    inherit compUnwrapped uiUnwrapped;
    cargoDepsArtifacts = shellArtifacts;
    tests =
      if fastCrane.hasCrane then
        {
          unit-comp = compUnwrapped.tests.unit;
          unit-ui = uiUnwrapped.tests.unit;
          unit = uiUnwrapped.tests.unit;
        }
      else
        fullUnwrappedFallback.tests;
  };

  meta = {
    description = "Pure-Rust Smithay Wayland compositor and GTK4 layer-shell desktop shell for Ringo";
    license = lib.licenses.gpl3Plus;
    platforms = lib.platforms.linux;
  };
}
