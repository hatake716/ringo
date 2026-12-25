# Files(RS) ファイルマネージャーの Rust 版 (desktop/ringo/apps/ringo-files-rs)。
#
# macOS Finder スタイルの GTK4 + libadwaita ファイルマネージャー。
# アイコン/リスト/カラム表示、マルチタブ、サイドバー (ブックマーク・クラウド・デバイス・タグ)、
# Quick Look、情報を見る、アーカイブ圧縮/展開、UDisks2 マウント、AirDrop 連携を提供する。
{
  lib,
  stdenvNoCC,
  rustPlatform,
  pkg-config,
  makeWrapper,
  wrapGAppsHook4,
  desktop-file-utils,
  gtk4,
  libadwaita,
  glib,
  gdk-pixbuf,
  graphene,
  pango,
  cairo,
  librsvg,
  adwaita-icon-theme,
  hicolor-icon-theme,
  gst_all_1,
  libarchive,
  xdg-utils,
  coreutils,
  util-linux,
  udisks,
  ffmpeg,
  poppler-utils,
  dbus,
  xvfb-run,
  localPackages,
  ...
}:

let
  macosDesktop = localPackages.ringo-schemas;
  glassSchemaDir = "${macosDesktop}/share/gnome-shell/extensions/desktop@ringo.local/schemas";
  appId = "org.ringo.FilesRs";
  assetsDir = ../desktop/ringo/apps/ringo-files-rs/assets;

  unwrapped = rustPlatform.buildRustPackage {
    pname = "files-rs-unwrapped";
    version = "0.2.0";

    src = lib.fileset.toSource {
      root = ../desktop/ringo;
      fileset = lib.fileset.difference
        (lib.fileset.unions [
          ../desktop/ringo/apps/ringo-files-rs
          ../desktop/ringo/apps/ringo-terminal-rs
          ../desktop/ringo/shell/ringo-common
        ])
        (lib.fileset.unions [
          (lib.fileset.maybeMissing ../desktop/ringo/apps/ringo-files-rs/target)
          (lib.fileset.maybeMissing ../desktop/ringo/apps/ringo-terminal-rs/target)
          (lib.fileset.maybeMissing ../desktop/ringo/shell/ringo-common/target)
        ]);
    };
    sourceRoot = "source/apps/ringo-files-rs";

    cargoLock = {
      lockFile = ../desktop/ringo/apps/ringo-files-rs/Cargo.lock;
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
      graphene
      pango
      cairo
      librsvg
      gst_all_1.gstreamer
      gst_all_1.gst-plugins-base
      gst_all_1.gst-plugins-good
      gst_all_1.gst-plugins-bad
      gst_all_1.gst-libav
    ];

    nativeCheckInputs = [
      libarchive
      ffmpeg
      poppler-utils
    ];

    env.CARGO_BUILD_RUSTFLAGS = "-C debuginfo=0";

    cargoBuildFlags = [ "--workspace" ];
    cargoTestFlags = [ "--workspace" ];

    doCheck = true;
    doInstallCheck = false;
  };
in
stdenvNoCC.mkDerivation {
  pname = "files-rs";
  version = "0.2.0";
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
    graphene
    pango
    cairo
    librsvg
    gst_all_1.gstreamer
    gst_all_1.gst-plugins-base
    gst_all_1.gst-plugins-good
    gst_all_1.gst-plugins-bad
    gst_all_1.gst-libav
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

    install -Dm644 /dev/stdin "$out/share/xdg-desktop-portal/portals/files-rs.portal" <<'PORTALEOF'
[portal]
DBusName=org.freedesktop.impl.portal.desktop.files_rs
Interfaces=org.freedesktop.impl.portal.FileChooser;
UseIn=ringo;gnome
PORTALEOF

    install -Dm644 /dev/stdin "$out/share/dbus-1/services/org.freedesktop.impl.portal.desktop.files_rs.service" <<SVCEOF
[D-BUS Service]
Name=org.freedesktop.impl.portal.desktop.files_rs
Exec=$out/bin/files-rs --file-chooser-portal
SVCEOF

    install -Dm644 /dev/stdin "$out/share/dbus-1/services/org.freedesktop.FileManager1.service" <<SVCEOF
[D-BUS Service]
Name=org.freedesktop.FileManager1
Exec=$out/bin/files-rs --file-manager-dbus
SVCEOF
    runHook postInstall
  '';

  preFixup = ''
    makeWrapper "${unwrapped}/bin/files-rs" "$out/bin/files-rs" \
      --set RINGO_DESKTOP_SCHEMA_DIR ${glassSchemaDir} \
      --set GSK_RENDERER cairo \
      --set GDK_DISABLE "gl,vulkan,dmabuf" \
      --prefix PATH : ${lib.makeBinPath [
        libarchive
        xdg-utils
        coreutils
        util-linux
        udisks
        ffmpeg
        poppler-utils
        librsvg
        glib
      ]} \
      "''${gappsWrapperArgs[@]}"
  '';

  doInstallCheck = true;
  nativeInstallCheckInputs = [
    dbus
    glib.bin
    xvfb-run
  ];

  installCheckPhase = ''
    runHook preInstallCheck

    test -x "$out/bin/files-rs"
    test -f "$out/share/applications/${appId}.desktop"
    test -f "$out/share/icons/hicolor/scalable/apps/${appId}.svg"
    test -f "$out/share/icons/hicolor/256x256/apps/${appId}.png"
    test -f "$out/share/xdg-desktop-portal/portals/files-rs.portal"
    test -f "$out/share/dbus-1/services/org.freedesktop.impl.portal.desktop.files_rs.service"
    grep -qF "$out/bin/files-rs --file-chooser-portal" \
      "$out/share/dbus-1/services/org.freedesktop.impl.portal.desktop.files_rs.service"
    test -f "$out/share/dbus-1/services/org.freedesktop.FileManager1.service"
    grep -qF "$out/bin/files-rs --file-manager-dbus" \
      "$out/share/dbus-1/services/org.freedesktop.FileManager1.service"

    "$out/bin/files-rs" --help > help.txt
    grep -q -- '--choose-file' help.txt
    grep -q -- '--choose-folders' help.txt
    grep -q -- '--accept-label' help.txt
    grep -q -- '--file-chooser-portal' help.txt
    grep -q -- '--file-manager-dbus' help.txt
    grep -q -- '--properties' help.txt
    "$out/bin/files-rs" --check

    grep -Eq 'GSK_RENDERER=.*cairo' "$out/bin/files-rs"
    grep -Eq 'GDK_DISABLE=.*gl,vulkan,dmabuf' "$out/bin/files-rs"
    grep -aqF "${glassSchemaDir}" "$out/bin/files-rs"

    tmp_home="$TMPDIR/smoke-home"
    tmp_run="$TMPDIR/smoke-run"
    mkdir -p "$tmp_home/Desktop" "$tmp_home/Documents" "$tmp_home/Downloads" \
      "$tmp_home/nixos" "$tmp_home/Dropbox" "$tmp_home/.config/gtk-3.0" \
      "$tmp_home/.local/share" "$tmp_home/.cache" "$tmp_run"
    chmod 700 "$tmp_run"

    cat > "$tmp_home/.config/gtk-3.0/bookmarks" <<EOF
file://$tmp_home/nixos nixos
file://$tmp_home/Dropbox Dropbox
EOF
    printf 'hello files-rs\n' > "$tmp_home/Desktop/readme.txt"
    mkdir -p "$tmp_home/Desktop/Projects"

    tmp_dbus="$TMPDIR/session.conf"
    cat > "$tmp_dbus" <<'DBUSEOF'
<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:tmpdir=/tmp</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
DBUSEOF

    HOME="$tmp_home" \
    XDG_RUNTIME_DIR="$tmp_run" \
    XDG_CONFIG_HOME="$tmp_home/.config" \
    XDG_DATA_HOME="$tmp_home/.local/share" \
    XDG_CACHE_HOME="$tmp_home/.cache" \
    XDG_STATE_HOME="$tmp_home/.local/state" \
    GSETTINGS_BACKEND=memory \
    GSK_RENDERER=cairo \
    GDK_BACKEND=x11 \
    GTK_A11Y=none \
    ADW_DISABLE_PORTAL=1 \
      xvfb-run -a dbus-run-session --config-file="$tmp_dbus" -- "$out/bin/files-rs" --smoke-test "$tmp_home/Desktop"

    mock_picker="$TMPDIR/mock-picker.sh"
    mock_mode_file="$TMPDIR/mock-picker-mode"
    printf 'ok\n' > "$mock_mode_file"
    cat > "$mock_picker" <<'PICKEOF'
#!/bin/sh
set -eu
mode="''${1:-}"
printf '%s\n' "$*" > "$MOCK_PICKER_LOG"
behavior="ok"
if [ -r "$MOCK_PICKER_MODE_FILE" ]; then
  behavior="$(cat "$MOCK_PICKER_MODE_FILE")"
fi
case "$behavior" in
  cancel)
    exit 1
    ;;
  sleep)
    exec sleep 30
    ;;
esac
if [ "$mode" = "--save-file" ]; then
  printf '%s\n' "$MOCK_SAVE_TARGET"
else
  printf '%s\n' "$MOCK_OPEN_TARGET"
fi
PICKEOF
    chmod +x "$mock_picker"

    HOME="$tmp_home" \
    XDG_RUNTIME_DIR="$tmp_run" \
    XDG_CONFIG_HOME="$tmp_home/.config" \
    XDG_DATA_HOME="$tmp_home/.local/share" \
    XDG_CACHE_HOME="$tmp_home/.cache" \
    XDG_STATE_HOME="$tmp_home/.local/state" \
    FILES_RS_PORTAL_PICKER_BIN="$mock_picker" \
    FILES_RS_OUT="$out" \
    SMOKE_HOME="$tmp_home" \
    TEST_TMPDIR="$TMPDIR" \
    MOCK_PICKER_MODE_FILE="$mock_mode_file" \
    MOCK_PICKER_LOG="$TMPDIR/picker-args.log" \
    MOCK_OPEN_TARGET="$tmp_home/Desktop/readme.txt" \
    MOCK_SAVE_TARGET="$tmp_home/Documents/saved.txt" \
      dbus-run-session --config-file="$tmp_dbus" -- sh -eu <<'DBUSTEST'
        "$FILES_RS_OUT/bin/files-rs" --file-chooser-portal &
        portal_pid=$!
        trap 'kill "$portal_pid" 2>/dev/null || true; wait "$portal_pid" 2>/dev/null || true' EXIT

        i=0
        while [ "$i" -lt 50 ]; do
          if gdbus call --session --dest org.freedesktop.DBus \
               --object-path /org/freedesktop/DBus \
               --method org.freedesktop.DBus.NameHasOwner \
               org.freedesktop.impl.portal.desktop.files_rs | grep -q 'true'; then
            break
          fi
          i=$((i + 1))
          sleep 0.1
        done

        open_res=$(gdbus call --session \
          --dest org.freedesktop.impl.portal.desktop.files_rs \
          --object-path /org/freedesktop/portal/desktop \
          --method org.freedesktop.impl.portal.FileChooser.OpenFile \
          /org/freedesktop/portal/desktop/request/test/open1 \
          com.example.Test "" "Open Title" \
          "{'accept_label': <'_Pick'>, 'multiple': <false>, 'directory': <false>}")
        printf '%s\n' "$open_res" | grep -q '(uint32 0,'
        printf '%s\n' "$open_res" | grep -q "file://$SMOKE_HOME/Desktop/readme.txt"
        grep -q -- '--choose-file' "$MOCK_PICKER_LOG"
        grep -q -- '--accept-label Pick' "$MOCK_PICKER_LOG"

        save_res=$(gdbus call --session \
          --dest org.freedesktop.impl.portal.desktop.files_rs \
          --object-path /org/freedesktop/portal/desktop \
          --method org.freedesktop.impl.portal.FileChooser.SaveFile \
          /org/freedesktop/portal/desktop/request/test/save1 \
          com.example.Test "" "Save Title" \
          "{'current_name': <'saved.txt'>}")
        printf '%s\n' "$save_res" | grep -q '(uint32 0,'
        printf '%s\n' "$save_res" | grep -q "file://$SMOKE_HOME/Documents/saved.txt"
        grep -q -- '--save-file' "$MOCK_PICKER_LOG"

        printf 'cancel\n' > "$MOCK_PICKER_MODE_FILE"
        cancel_res=$(gdbus call --session \
          --dest org.freedesktop.impl.portal.desktop.files_rs \
          --object-path /org/freedesktop/portal/desktop \
          --method org.freedesktop.impl.portal.FileChooser.OpenFile \
          /org/freedesktop/portal/desktop/request/test/cancel1 \
          com.example.Test "" "Cancel Title" "{}")
        printf '%s\n' "$cancel_res" | grep -q '(uint32 1,'

        printf 'sleep\n' > "$MOCK_PICKER_MODE_FILE"
        gdbus call --session \
          --dest org.freedesktop.impl.portal.desktop.files_rs \
          --object-path /org/freedesktop/portal/desktop \
          --method org.freedesktop.impl.portal.FileChooser.OpenFile \
          /org/freedesktop/portal/desktop/request/test/close1 \
          com.example.Test "" "Close Title" "{}" > "$TEST_TMPDIR/close-res.txt" &
        call_pid=$!

        j=0
        while [ "$j" -lt 50 ]; do
          if gdbus introspect --session \
               --dest org.freedesktop.impl.portal.desktop.files_rs \
               --object-path /org/freedesktop/portal/desktop/request/test/close1 >/dev/null 2>&1; then
            break
          fi
          j=$((j + 1))
          sleep 0.1
        done

        gdbus call --session \
          --dest org.freedesktop.impl.portal.desktop.files_rs \
          --object-path /org/freedesktop/portal/desktop/request/test/close1 \
          --method org.freedesktop.impl.portal.Request.Close >/dev/null
        wait "$call_pid"
        grep -q '(uint32 2,' "$TEST_TMPDIR/close-res.txt"
DBUSTEST

    mock_fm1="$TMPDIR/mock-fm1.sh"
    cat > "$mock_fm1" <<'FM1EOF'
#!/bin/sh
set -eu
printf '%s\n' "$*" >> "$MOCK_FM1_LOG"
FM1EOF
    chmod +x "$mock_fm1"

    HOME="$tmp_home" \
    XDG_RUNTIME_DIR="$tmp_run" \
    XDG_CONFIG_HOME="$tmp_home/.config" \
    XDG_DATA_HOME="$tmp_home/.local/share" \
    XDG_CACHE_HOME="$tmp_home/.cache" \
    XDG_STATE_HOME="$tmp_home/.local/state" \
    FILES_RS_FM1_BIN="$mock_fm1" \
    FILES_RS_OUT="$out" \
    SMOKE_HOME="$tmp_home" \
    MOCK_FM1_LOG="$TMPDIR/fm1-args.log" \
      dbus-run-session --config-file="$tmp_dbus" -- sh -eu <<'FM1TEST'
        "$FILES_RS_OUT/bin/files-rs" --file-manager-dbus &
        fm1_pid=$!
        trap 'kill "$fm1_pid" 2>/dev/null || true; wait "$fm1_pid" 2>/dev/null || true' EXIT

        i=0
        while [ "$i" -lt 50 ]; do
          if gdbus call --session --dest org.freedesktop.DBus \
               --object-path /org/freedesktop/DBus \
               --method org.freedesktop.DBus.NameHasOwner \
               org.freedesktop.FileManager1 | grep -q 'true'; then
            break
          fi
          i=$((i + 1))
          sleep 0.1
        done

        gdbus call --session \
          --dest org.freedesktop.FileManager1 \
          --object-path /org/freedesktop/FileManager1 \
          --method org.freedesktop.FileManager1.ShowItems \
          "['file://$SMOKE_HOME/Desktop/readme.txt']" "tok-1" >/dev/null
        gdbus call --session \
          --dest org.freedesktop.FileManager1 \
          --object-path /org/freedesktop/FileManager1 \
          --method org.freedesktop.FileManager1.ShowFolders \
          "['file://$SMOKE_HOME/Documents']" "tok-2" >/dev/null
        gdbus call --session \
          --dest org.freedesktop.FileManager1 \
          --object-path /org/freedesktop/FileManager1 \
          --method org.freedesktop.FileManager1.ShowItemProperties \
          "['file://$SMOKE_HOME/Desktop/readme.txt']" "tok-3" >/dev/null

        grep -qF -- "--select $SMOKE_HOME/Desktop/readme.txt" "$MOCK_FM1_LOG"
        grep -qF -- "$SMOKE_HOME/Documents" "$MOCK_FM1_LOG"
        grep -qF -- "--properties $SMOKE_HOME/Desktop/readme.txt" "$MOCK_FM1_LOG"
FM1TEST

    runHook postInstallCheck
  '';

  passthru = {
    tests = unwrapped.tests;
  };

  meta = {
    description = "Files(RS) file manager in Rust (GTK4 + libadwaita)";
    license = lib.licenses.mit;
    mainProgram = "files-rs";
    platforms = lib.platforms.linux;
  };
}
