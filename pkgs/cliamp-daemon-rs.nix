# cliamp ヘッドレス音楽デーモン + Spotify Soloist ツールの Rust 版 (desktop/ringo/apps/cliamp-daemon-rs)。
# 手動 TUI / cliamp setup には nixpkgs 標準版の pkgs.cliamp を使い、
# シェルスクリプト版 (pkgs/cliamp-support/soloist-tools.nix) はフォールバック用に残してある。
{
  lib,
  pkgs,
  stdenv,
  stdenvNoCC,
  gtkWorkspaces,
  ...
}:

let
  nixLd = "${stdenv.cc.bintools.dynamicLinker}";
  soloistLibPath = lib.makeLibraryPath [
    stdenv.cc.cc.lib
    pkgs.pipewire
    pkgs.libpulseaudio
  ];
  unwrapped = gtkWorkspaces.mkDesktopGtkPackage {
    pname = "cliamp-daemon-rs-unwrapped";
    version = "2.4.0";
    overlaySubdirs = [ "apps/cliamp-daemon-rs" ];
    fileset = [
      (lib.fileset.difference
        ../desktop/ringo/apps/cliamp-daemon-rs
        (lib.fileset.maybeMissing ../desktop/ringo/apps/cliamp-daemon-rs/target)
      )
    ];
    cargoExtraArgs = "-p cliamp-daemon-rs";
    env = {
      SOLOIST_NIX_LD = nixLd;
      SOLOIST_NIX_LD_LIBRARY_PATH = soloistLibPath;
      SOLOIST_SSL_CERT_FILE = "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt";
      SOLOIST_AVAHI_PUBLISH_BIN = "${pkgs.avahi}/bin/avahi-publish-service";
    };
    doInstallCheck = false;
  };
in
stdenvNoCC.mkDerivation {
  pname = "cliamp-daemon-rs";
  version = "2.4.0";
  dontUnpack = true;
  dontConfigure = true;
  dontBuild = true;

  nativeBuildInputs = [ pkgs.makeWrapper ];
  nativeInstallCheckInputs = [ pkgs.python3 pkgs.gnutar pkgs.gzip ];

  passthru = {
    guiIpcApi = 1;
    inherit unwrapped;
    cargoDepsArtifacts = unwrapped.cargoDepsArtifacts or null;
    tests = unwrapped.tests or { };
  };

  installPhase = ''
    runHook preInstall
    mkdir -p "$out/bin"
    makeWrapper "${unwrapped}/bin/cliamp-daemon" "$out/bin/cliamp-daemon" \
      --set SSL_CERT_FILE "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt" \
      --suffix PATH : ${lib.makeBinPath [ pkgs.pulseaudio pkgs.pipewire pkgs.yt-dlp pkgs.ffmpeg pkgs.xdg-utils ]}
    ln -s "${unwrapped}/bin/cliamp-music-soloist" "$out/bin/cliamp-music-soloist"
    ln -s "${unwrapped}/bin/cliamp-music-soloist-install" "$out/bin/cliamp-music-soloist-install"
    runHook postInstall
  '';

  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    for bin in cliamp-daemon cliamp-music-soloist cliamp-music-soloist-install; do
      if ${pkgs.glibc.bin}/bin/ldd "${unwrapped}/bin/$bin" | grep -qiE 'libgtk-4|libadwaita'; then
        echo "cliamp-daemon-rs unwrapped binary $bin must not link libgtk-4 or libadwaita" >&2
        exit 1
      fi
    done
    "$out/bin/cliamp-daemon" --version | grep -q "2.4.0"

    export HOME="$TMPDIR/home"
    export XDG_DATA_HOME="$TMPDIR/empty"
    mkdir -p "$HOME" "$XDG_DATA_HOME"
    set +e
    "$out/bin/cliamp-music-soloist" --version >/dev/null 2>&1
    rc=$?
    set -e
    if [ "$rc" -ne 127 ]; then
      echo "expected exit code 127 when soloist is missing, got $rc" >&2
      exit 1
    fi

    cat > "$TMPDIR/fake-soloist" <<'EOF'
#!/bin/sh
printf 'NIX_LD=%s\nNIX_LD_LIBRARY_PATH=%s\nARGS=%s\n' "$NIX_LD" "$NIX_LD_LIBRARY_PATH" "$*"
EOF
    chmod 700 "$TMPDIR/fake-soloist"
    SOLOIST_OUT="$(NIX_LD=/nonexistent NIX_LD_LIBRARY_PATH=/nonexistent SOLOIST_BIN_OVERRIDE="$TMPDIR/fake-soloist" "$out/bin/cliamp-music-soloist" --session-dir /tmp/d set-key)"
    echo "$SOLOIST_OUT" | grep -q "pipewire"
    echo "$SOLOIST_OUT" | grep -q "pulseaudio"
    echo "$SOLOIST_OUT" | grep -q -- "--data-dir /tmp/d setup-api-key"

    mkdir -p "$TMPDIR/mock-src"
    cat > "$TMPDIR/mock-src/soloist" <<'EOF'
#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "soloist mock 1.4.0"
  exit 0
fi
exit 0
EOF
    chmod 700 "$TMPDIR/mock-src/soloist"
    printf '# Changelog\nmock\n' > "$TMPDIR/mock-src/CHANGELOG.md"
    tar -czf "$TMPDIR/mock-soloist.tar.gz" -C "$TMPDIR/mock-src" soloist CHANGELOG.md
    env -i HOME="$TMPDIR/home" XDG_DATA_HOME="$TMPDIR/inst" \
      SOLOIST_ARCHIVE_URL="file://$TMPDIR/mock-soloist.tar.gz" \
      "$out/bin/cliamp-music-soloist-install"
    test -x "$TMPDIR/inst/cliamp-music/soloist/soloist"
    test -f "$TMPDIR/inst/cliamp-music/soloist/CHANGELOG.md"

    check_ipc() {
      python3 - "$1" <<'PY'
import json, socket, sys, time
sock_path = sys.argv[1]
deadline = time.monotonic() + 3.0
while True:
    try:
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        s.connect(sock_path)
        break
    except OSError:
        s.close()
        if time.monotonic() >= deadline:
            raise
        time.sleep(0.05)

def rpc(payload):
    s.sendall((json.dumps(payload) + "\n").encode())
    buf = b""
    while not buf.endswith(b"\n"):
        chunk = s.recv(4096)
        assert chunk, "unexpected EOF"
        buf += chunk
    return json.loads(buf.decode())

caps = rpc({"cmd": "capabilities"})
assert caps.get("ok") is True and caps.get("api") == 1, caps
st = rpc({"cmd": "status"})
assert st.get("ok") is True and st.get("api") == 1 and st.get("state") == "stopped", st
s.close()
PY
    }

    SOCK="$TMPDIR/cliamp-test.sock"
    "$out/bin/cliamp-daemon" --socket "$SOCK" --provider spotify &
    DAEMON_PID=$!
    trap "kill $DAEMON_PID 2>/dev/null || true; wait $DAEMON_PID 2>/dev/null || true" EXIT
    check_ipc "$SOCK"
    kill "$DAEMON_PID"
    wait "$DAEMON_PID"
    test ! -e "$SOCK"
    test ! -e "$SOCK.pid"
    trap - EXIT

    # The first queued request starts the daemon. Only the listening socket's
    # owner can remove its pathname when the daemon stops.
    ${pkgs.systemd}/bin/systemd-socket-activate -l "$SOCK" \
      "$out/bin/cliamp-daemon" --socket-activation --provider spotify &
    DAEMON_PID=$!
    trap "kill $DAEMON_PID 2>/dev/null || true; wait $DAEMON_PID 2>/dev/null || true" EXIT
    check_ipc "$SOCK"
    kill "$DAEMON_PID"
    wait "$DAEMON_PID"
    test -S "$SOCK"
    test ! -e "$SOCK.pid"
    trap - EXIT
    runHook postInstallCheck
  '';

  meta = {
    description = "Headless Rust daemon and Spotify Soloist tools for cliamp IPC API 1";
    license = lib.licenses.mit;
    platforms = lib.platforms.linux;
    mainProgram = "cliamp-daemon";
  };
}
