# Soloist is distributed by Spotify. Only the launcher and downloader go into
# the Nix store; each user keeps the official executable and its notices locally.
{ lib, stdenv, writeShellScriptBin, symlinkJoin, coreutils, curl, cacert, gnutar, gzip, util-linux, pipewire, libpulseaudio }:
let
  linuxLoader = stdenv.cc.bintools.dynamicLinker;
  libraries = lib.makeLibraryPath [ stdenv.cc.cc.lib pipewire libpulseaudio ];
  setup = ''
    set -euo pipefail
    umask 077
    installation="''${XDG_DATA_HOME:-$HOME/.local/share}/cliamp-music/soloist"
  '';
  launch = writeShellScriptBin "cliamp-music-soloist" ''
    ${setup}
    if [[ ! -x "$installation/soloist" ]]; then
      echo 'Spotify Soloist is not installed. Run cliamp-music-soloist-install.' >&2
      exit 127
    fi
    # Keep /proc/self/exe on the vendor executable for Soloist's subprocesses.
    # This host enables programs.nix-ld for the upstream ELF interpreter.
    export NIX_LD=${linuxLoader}
    export NIX_LD_LIBRARY_PATH=${libraries}
    exec "$installation/soloist" "$@"
  '';
  install = writeShellScriptBin "cliamp-music-soloist-install" ''
    ${setup}
    export PATH=${lib.makeBinPath [ coreutils curl gnutar gzip util-linux ]}
    mkdir -p "$installation"
    exec 9>"$installation/.install.lock"
    flock 9
    stage=$(mktemp -d "$installation/.update.XXXXXXXX")
    trap 'rm -rf -- "$stage"' EXIT
    # Official Linux x86_64 archive listed at
    # https://developer.spotify.com/documentation/soloist/reference/downloads-and-updates
    curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
      --cacert ${cacert}/etc/ssl/certs/ca-bundle.crt --connect-timeout 15 --max-time 120 \
      --retry 2 --output "$stage/archive.tar.gz" \
      https://soloist-builds.spotifycdn.com/soloist_release_x86_64.tar.gz
    for name in soloist THIRD_PARTY_LICENSES.txt CHANGELOG.md; do
      tar -xOzf "$stage/archive.tar.gz" -- "$name" > "$stage/$name"
      test -s "$stage/$name"
    done
    chmod 700 "$stage/soloist"
    ${linuxLoader} --library-path ${libraries} "$stage/soloist" --version
    ${linuxLoader} --library-path ${libraries} "$stage/soloist" setup-api-key --help >/dev/null
    mv -fT "$stage/THIRD_PARTY_LICENSES.txt" "$installation/THIRD_PARTY_LICENSES.txt"
    mv -fT "$stage/CHANGELOG.md" "$installation/CHANGELOG.md"
    mv -fT "$stage/soloist" "$installation/soloist"
  '';
in
symlinkJoin {
  name = "cliamp-music-soloist-tools";
  paths = [ launch install ];
  meta.platforms = [ "x86_64-linux" ];
}
