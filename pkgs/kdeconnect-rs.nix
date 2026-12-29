# KDE Connect 常駐デーモンおよび CLI の非 Qt/非 GTK Rust 実装。
{
  pkgs,
  lib,
  localPackages,
  ...
}:

pkgs.stdenvNoCC.mkDerivation {
  pname = "kdeconnect-rs";
  version = "26.08.3";
  dontUnpack = true;

  nativeBuildInputs = [ pkgs.makeWrapper ];

  installPhase = ''
    runHook preInstall
    mkdir -p \
      "$out/bin" \
      "$out/share/dbus-1/services" \
      "$out/etc/xdg/autostart" \
      "$out/share/applications" \
      "$out/share/icons/hicolor/scalable/apps"

    makeWrapper "${localPackages.services-rs.groups.kdeconnect}/bin/kdeconnectd-bin" "$out/bin/kdeconnectd" \
      --set KDECONNECT_SSHFS_BIN "${lib.getExe pkgs.sshfs}" \
      --prefix PATH : "${lib.makeBinPath [ pkgs.sshfs pkgs.xdg-utils ]}"

    ln -s "${localPackages.services-rs.groups.kdeconnect}/bin/kdeconnect-cli-bin" "$out/bin/kdeconnect-cli"

    cat > "$out/share/dbus-1/services/org.kde.kdeconnect.service" <<EOF
[D-BUS Service]
Name=org.kde.kdeconnect
Exec=$out/bin/kdeconnectd
EOF

    cat > "$out/etc/xdg/autostart/org.kde.kdeconnect.daemon.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=KDE Connect
Exec=$out/bin/kdeconnectd
Icon=kdeconnect
NoDisplay=true
StartupNotify=false
X-KDE-autostart-phase=1
X-GNOME-Autostart-enabled=true
EOF

    cp "$out/etc/xdg/autostart/org.kde.kdeconnect.daemon.desktop" \
      "$out/share/applications/org.kde.kdeconnect.daemon.desktop"

    cat > "$out/share/icons/hicolor/scalable/apps/kdeconnect.svg" <<'EOF'
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <rect x="14" y="6" width="36" height="52" rx="6" fill="#2b74c7"/>
  <rect x="18" y="12" width="28" height="36" rx="2" fill="#f5f7fa"/>
  <circle cx="32" cy="53" r="2.2" fill="#f5f7fa"/>
  <path d="M26 24l12 6-12 6z" fill="#2b74c7"/>
</svg>
EOF
    runHook postInstall
  '';

  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    for bin in kdeconnectd-bin kdeconnect-cli-bin; do
      if ${pkgs.glibc.bin}/bin/ldd "${localPackages.services-rs.groups.kdeconnect}/bin/$bin" | grep -qiE 'libQt6|libgtk'; then
        echo "$bin must not link Qt6 or GTK" >&2
        exit 1
      fi
    done
    "$out/bin/kdeconnectd" --version | grep -q "kdeconnectd"
    "$out/bin/kdeconnect-cli" --version | grep -q "kdeconnect-cli"
    export HOME="$TMPDIR/home"
    mkdir -p "$HOME"
    "$out/bin/kdeconnectd" --self-check
    runHook postInstallCheck
  '';

  passthru = {
    tests = localPackages.services-rs.groups.kdeconnect.tests or { };
  };

  meta = {
    description = "KDE Connect daemon and CLI implemented in Rust without Qt or GTK";
    license = lib.licenses.gpl2Plus;
    mainProgram = "kdeconnect-cli";
    platforms = [ "x86_64-linux" ];
  };
}
