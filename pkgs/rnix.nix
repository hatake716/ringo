# RNIX — Snix ベースの純 Rust 製 Nix / NixOS ビルドシステム (apps/rnix-rs)。
# C++ Nix の完全ドロップイン代替として `rnix`・`nix`・`nix-*`・`nixos-*` と
# `nix-daemon` の systemd ユニットおよび tmpfiles.d 設定を提供する。
{
  lib,
  rustPlatform,
  pkg-config,
  protobuf,
  cmake,
  aws-lc,
  sqlite,
  zstd,
  xz,
  zlib,
  makeWrapper,
  bubblewrap,
  busybox-sandbox-shell,
  cacert,
  coreutils,
  git,
  ...
}:

let
  srcDir = ../apps/rnix-rs/snix;
  version = "2.28.0-rnix";
  nixCompatAliases = [
    "nix"
    "nix-build"
    "nix-instantiate"
    "nix-store"
    "nix-hash"
    "nix-env"
    "nix-shell"
    "nix-prefetch-url"
    "nix-copy-closure"
    "nix-collect-garbage"
    "nix-channel"
    "nix-daemon"
    "nixos-rebuild"
    "nixos-option"
    "nixos-version"
  ];
in
rustPlatform.buildRustPackage {
  pname = "rnix";
  inherit version;

  src = lib.fileset.toSource {
    root = srcDir;
    fileset = lib.fileset.difference srcDir (lib.fileset.maybeMissing (srcDir + "/target"));
  };

  cargoLock = {
    lockFile = ../apps/rnix-rs/snix/Cargo.lock;
  };

  cargoBuildFlags = [
    "-p"
    "rnix-cli"
  ];
  cargoTestFlags = [
    "-p"
    "rnix-cli"
  ];

  nativeBuildInputs = [
    pkg-config
    protobuf
    cmake
    makeWrapper
  ];

  buildInputs = [
    aws-lc
    sqlite
    zstd
    xz
    zlib
  ];

  dontUseCmakeConfigure = true;

  env = {
    SNIX_BUILD_SANDBOX_SHELL = "${busybox-sandbox-shell}/bin/busybox";
  };

  preBuild = ''
    mkdir -p "$TMPDIR/proto-root"
    ln -sfn "$PWD" "$TMPDIR/proto-root/snix"
    export PROTO_ROOT="$TMPDIR/proto-root"
  '';

  preCheck = ''
    mkdir -p "$TMPDIR/proto-root"
    ln -sfn "$PWD" "$TMPDIR/proto-root/snix"
    export PROTO_ROOT="$TMPDIR/proto-root"
  '';

  postInstall = ''
    wrapProgram "$out/bin/rnix" \
      --inherit-argv0 \
      --prefix PATH : ${
        lib.makeBinPath [
          bubblewrap
          busybox-sandbox-shell
          coreutils
          git
        ]
      } \
      --set-default SNIX_BUILD_SANDBOX_SHELL "${busybox-sandbox-shell}/bin/busybox" \
      --set-default SSL_CERT_FILE "${cacert}/etc/ssl/certs/ca-bundle.crt" \
      --set-default NIX_SSL_CERT_FILE "${cacert}/etc/ssl/certs/ca-bundle.crt"

    for cmd in ${lib.concatStringsSep " " nixCompatAliases}; do
      ln -sfn rnix "$out/bin/$cmd"
    done

    install -Dm644 /dev/stdin "$out/lib/systemd/system/nix-daemon.service" <<EOF
    [Unit]
    Description=RNIX Nix Daemon
    RequiresMountsFor=/nix/store
    RequiresMountsFor=/nix/var/nix/db
    ConditionPathIsReadWrite=/nix/var/nix/daemon-socket

    [Service]
    ExecStart=@$out/bin/nix-daemon nix-daemon --daemon
    KillMode=process
    LimitNOFILE=1048576
    TasksMax=1048576
    OOMPolicy=continue
    EOF

    install -Dm644 /dev/stdin "$out/lib/systemd/system/nix-daemon.socket" <<EOF
    [Unit]
    Description=RNIX Nix Daemon Socket
    Before=multi-user.target

    [Socket]
    ListenStream=/nix/var/nix/daemon-socket/socket
    SocketMode=0666

    [Install]
    WantedBy=sockets.target
    EOF

    install -Dm644 /dev/stdin "$out/lib/tmpfiles.d/nix-daemon.conf" <<EOF
    d /nix/var/nix/daemon-socket 0755 root root -
    d /nix/var/nix/db 0755 root root -
    d /nix/var/nix/profiles 0755 root root -
    d /nix/var/nix/gcroots 0755 root root -
    EOF
  '';

  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    test -x "$out/bin/rnix"
    for cmd in ${lib.concatStringsSep " " nixCompatAliases}; do
      test -x "$out/bin/$cmd"
    done
    test -f "$out/lib/systemd/system/nix-daemon.service"
    test -f "$out/lib/systemd/system/nix-daemon.socket"
    test -f "$out/lib/tmpfiles.d/nix-daemon.conf"

    "$out/bin/rnix" --version | grep -q "2.28.0-rnix"
    "$out/bin/nix" --version | grep -q "2.28.0-rnix"
    "$out/bin/nixos-rebuild" --help | grep -q "switch"
    test "$("$out/bin/nix-instantiate" --eval -E '1 + 2')" = "3"
    "$out/bin/nix-build" --quiet --expr '{}' --no-out-link
    "$out/bin/nix-build" --quiet --expr '{ a = { b = 1; }; }' --no-out-link

    tmp_conf="$TMPDIR/rnix-install-check-conf"
    mkdir -p "$tmp_conf"
    cat > "$tmp_conf/nix.conf" <<'EOF'
    experimental-features = nix-command flakes
    sandbox = true
    EOF
    NIX_CONF_DIR="$tmp_conf" "$out/bin/nix" config show --no-net --option experimental-features nix-command | grep -q "experimental-features"
    runHook postInstallCheck
  '';

  meta = {
    description = "RNIX — Pure-Rust Nix & NixOS build system based on Snix";
    homepage = "https://github.com/hatake716/RNIX";
    license = lib.licenses.gpl3Only;
    platforms = lib.platforms.linux;
    mainProgram = "rnix";
    priority = 4;
  };
}
