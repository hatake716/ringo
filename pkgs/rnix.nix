# RNIX — Snix ベースの純 Rust 製 Nix / NixOS ビルドシステム (apps/rnix-rs)。
# C++ Nix の完全ドロップイン代替として `rnix`・`nix`・`nix-*`・`nixos-*` と
# `nix-daemon` の systemd ユニットおよび tmpfiles.d 設定を提供する。
#
# unwrapped バイナリと薄い stdenvNoCC ラッパーに分離し、ラッパーやユニット定義の変更時に
# 124k LOC の Rust 再コンパイルが発生しないようにする。
{
  lib,
  stdenv,
  stdenvNoCC,
  glibc,
  rustPlatform,
  fastCrane ? null,
  pkg-config,
  protobuf,
  cmake,
  rsync,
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
  gitMinimal,
  llvmPackages_23,
  targetCpu ? "x86-64-v3",
  enablePgo ? true,
  enableBolt ? true,
  ...
}:

let
  srcDir = ../apps/rnix-rs/snix;
  version = "2.28.0-rnix";
  lockFile = ../apps/rnix-rs/snix/Cargo.lock;
  depsSrc = lib.cleanSourceWith {
    src = srcDir;
    name = "source";
    filter = path: type:
      builtins.baseNameOf path != "target" && lib.cleanSourceFilter path type;
  };
  src = lib.fileset.toSource {
    root = srcDir;
    fileset = lib.fileset.difference srcDir (lib.fileset.maybeMissing (srcDir + "/target"));
  };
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

  nativeBuildInputs = [
    pkg-config
    protobuf
    cmake
  ];

  buildInputs = [
    aws-lc
    sqlite
    zstd
    xz
    zlib
  ];

  runtimeLibPath = lib.makeLibraryPath (
    buildInputs
    ++ [
      stdenv.cc.cc.lib
      glibc
    ]
  );

  cpuRustflag = lib.optionalString (targetCpu != null && targetCpu != "") " -C target-cpu=${targetCpu}";
  baseRustflags = "-C debuginfo=0${cpuRustflag}";
  commonEnv = {
    SNIX_BUILD_SANDBOX_SHELL = "${busybox-sandbox-shell}/bin/busybox";
    CARGO_BUILD_RUSTFLAGS = baseRustflags;
    CARGO_PROFILE_RELEASE_LTO = "thin";
    CARGO_PROFILE_RELEASE_CODEGEN_UNITS = "16";
    CARGO_PROFILE_RELEASE_STRIP = "symbols";
  };

  trainingScript = ''
    run_rnix_training() {
      local bin_path="$1"
      local tag="$2"
      local root="$TMPDIR/rnix-train-$tag"
      local abs_bin
      abs_bin="$(realpath "$bin_path")"

      rm -rf "$root"
      mkdir -p "$root/bin" "$root/home" "$root/cache" "$root/store" \
        "$root/work/repo" "$root/work/tree/a" "$root/work/tree/b"

      for cmd in rnix nix nix-build nix-instantiate nix-store nix-hash nix-collect-garbage; do
        ln -sfn "$abs_bin" "$root/bin/$cmd"
      done

      local store_uri="local?root=$root/store"
      local old_path="$PATH"
      export PATH="$root/bin:${gitMinimal}/bin:$PATH"
      export HOME="$root/home"
      export XDG_CACHE_HOME="$root/cache"
      export NIX_CONFIG="experimental-features = nix-command flakes"
      export SSL_CERT_FILE="${cacert}/etc/ssl/certs/ca-bundle.crt"
      export NIX_SSL_CERT_FILE="${cacert}/etc/ssl/certs/ca-bundle.crt"

      echo "[train-$tag] evaluator benchmarks (foldl', sort, replaceStrings, fixpoint)"
      "$root/bin/nix" eval --offline --store "$store_uri" --no-eval-cache \
        --expr 'let n = 50000; xs = builtins.genList (i: i + 1) n; in builtins.foldl'\''' (a: b: a + b) 0 xs' >/dev/null
      "$root/bin/nix" eval --offline --store "$store_uri" --no-eval-cache \
        --expr 'let xs = builtins.genList (i: 4000 - i) 4000; in builtins.length (builtins.sort (a: b: a < b) xs)' >/dev/null
      "$root/bin/nix" eval --offline --store "$store_uri" --no-eval-cache \
        --expr 'let xs = builtins.genList (i: "item-''${toString i}-abcdef") 3000; in builtins.stringLength (builtins.concatStringsSep "," (map (s: builtins.replaceStrings ["item" "abcdef"] ["mod" "xyz"] s) xs))' >/dev/null
      "$root/bin/nix" eval --offline --store "$store_uri" --no-eval-cache \
        --expr 'let fix = f: let x = f x; in x; mkLayer = n: self: builtins.listToAttrs (builtins.genList (i: { name = "k''${toString i}"; value = if i == 0 then n else (self."k''${toString (i - 1)}" or 0) + 1; }) 250); res = fix (self: (mkLayer 1 self) // (mkLayer 2 self) // { extra = self.k249; }); in builtins.deepSeq res res.k249' >/dev/null

      echo "[train-$tag] NAR, git-hash, add-path, verify, optimise"
      local idx=1
      while [ "$idx" -le 40 ]; do
        printf 'payload-%02d-abcdef\n' "$idx" > "$root/work/tree/a/f$idx.txt"
        cp "$root/work/tree/a/f$idx.txt" "$root/work/tree/b/f$idx.txt"
        idx=$((idx + 1))
      done
      "$root/bin/nix" hash path --sri "$root/work/tree" >/dev/null
      "$root/bin/nix" hash path --mode git --sri "$root/work/tree" >/dev/null
      "$root/bin/nix" hash path --sri "$root/work/tree/a" "$root/work/tree/b" >/dev/null
      local added
      added="$("$root/bin/nix" store add-path --store "$store_uri" "$root/work/tree")"
      "$root/bin/nix" store add-path --store "$store_uri" "$root/work/tree/a" >/dev/null
      "$root/bin/nix" store add-path --store "$store_uri" "$root/work/tree/b" >/dev/null
      "$root/bin/nix" store dump-path --store "$store_uri" "$added" >/dev/null
      "$root/bin/nix" store verify --store "$store_uri" --all --check-contents >/dev/null
      "$root/bin/nix" store optimise --store "$store_uri" >/dev/null

      echo "[train-$tag] git flake & multi-attr instantiation"
      cat > "$root/work/repo/flake.nix" <<'EOF'
{
  outputs = { self }: {
    packages.x86_64-linux.default = derivation {
      name = "train-flake";
      system = "x86_64-linux";
      builder = "/bin/sh";
      args = [ "-c" "true" ];
    };
  };
}
EOF
      idx=1
      while [ "$idx" -le 40 ]; do
        printf 'tracked-%02d\n' "$idx" > "$root/work/repo/t$idx.txt"
        idx=$((idx + 1))
      done
      (
        cd "$root/work/repo"
        ${gitMinimal}/bin/git init --quiet
        ${gitMinimal}/bin/git config user.name "RNIX PGO"
        ${gitMinimal}/bin/git config user.email "pgo@rnix.local"
        ${gitMinimal}/bin/git add .
        GIT_AUTHOR_DATE="1700000000 +0000" GIT_COMMITTER_DATE="1700000000 +0000" \
          ${gitMinimal}/bin/git commit --quiet -m "init"
      )
      "$root/bin/nix" flake metadata --offline --store "$store_uri" "$root/work/repo" >/dev/null
      "$root/bin/nix-instantiate" --store "$store_uri" --eval --impure \
        -E "builtins.fetchGit { url = \"file://$root/work/repo\"; }" >/dev/null
      echo "dirty" >> "$root/work/repo/t1.txt"
      "$root/bin/nix" flake metadata --offline --store "$store_uri" "$root/work/repo" >/dev/null
      "$root/bin/nix-instantiate" --store "$store_uri" --eval --impure \
        -E "builtins.fetchGit { url = \"file://$root/work/repo\"; }" >/dev/null

      cat > "$root/work/multi.nix" <<'EOF'
let
  sys = builtins.currentSystem;
  mk = n: derivation {
    name = n;
    system = sys;
    builder = "/bin/sh";
    args = [ "-c" "true" ];
  };
in {
  a = mk "pgo-a";
  b = mk "pgo-b";
  c = mk "pgo-c";
}
EOF
      local drv_a
      drv_a="$("$root/bin/nix-instantiate" --store "$store_uri" "$root/work/multi.nix" -A a -A b -A c | head -n1)"
      "$root/bin/nix-store" --store "$store_uri" -q --requisites "$drv_a" >/dev/null
      export PATH="$old_path"
    }
  '';

  protoSetup = ''
    mkdir -p "$TMPDIR/proto-root"
    ln -sfn "$PWD" "$TMPDIR/proto-root/snix"
    export PROTO_ROOT="$TMPDIR/proto-root"
  '';

  hasCrane = fastCrane != null && fastCrane.hasCrane;

  craneArtifacts =
    if hasCrane then
      let
        craneLib = fastCrane.craneLib;
        dummySrc = craneLib.mkDummySrc {
          src = depsSrc;
          cargoLock = lockFile;
        };
        cargoVendorDir = craneLib.vendorCargoDeps {
          cargoLock = lockFile;
        };
      in
      craneLib.buildDepsOnly {
        pname = "rnix-deps";
        inherit
          version
          dummySrc
          cargoVendorDir
          nativeBuildInputs
          buildInputs
          ;
        cargoLock = lockFile;
        cargoExtraArgs = "--locked -p rnix-cli";
        dontUseCmakeConfigure = true;
        doCheck = false;
        installCargoArtifactsMode = "use-symlink";
        env = commonEnv;
        preBuild = protoSetup;
      }
    else
      null;

  unwrapped =
    if hasCrane then
      let
        craneLib = fastCrane.craneLib;
        cargoVendorDir = craneLib.vendorCargoDeps {
          cargoLock = lockFile;
        };
      in
      craneLib.buildPackage (
        {
          pname = "rnix-unwrapped";
          inherit
            version
            src
            cargoVendorDir
            buildInputs
            ;
          cargoArtifacts = craneArtifacts;
          nativeBuildInputs =
            [ rsync ]
            ++ nativeBuildInputs
            ++ lib.optionals (enablePgo || enableBolt) [
              gitMinimal
              llvmPackages_23.llvm
            ]
            ++ lib.optionals enableBolt [
              llvmPackages_23.lld
              llvmPackages_23.bolt
            ];
          cargoLock = lockFile;
          cargoExtraArgs = "--locked -p rnix-cli";
          dontUseCmakeConfigure = true;
          doCheck = false;
          doInstallCheck = false;
          dontStrip = enableBolt;
          disallowedReferences =
            lib.optionals (enablePgo || enableBolt) [ llvmPackages_23.llvm ]
            ++ lib.optionals enableBolt [
              llvmPackages_23.lld
              llvmPackages_23.bolt
            ];
          doNotPostBuildInstallCargoArtifacts = enablePgo || enableBolt;
          doNotPostBuildInstallCargoBinaries = enablePgo || enableBolt;
          env = commonEnv;
          preBuild = protoSetup;
          passthru = {
            cargoDepsArtifacts = craneArtifacts;
            tests = {
              unit = craneLib.cargoTest {
                pname = "rnix";
                inherit
                  version
                  src
                  cargoVendorDir
                  buildInputs
                  ;
                cargoArtifacts = craneArtifacts;
                nativeBuildInputs = [ rsync ] ++ nativeBuildInputs;
                cargoLock = lockFile;
                cargoExtraArgs = "--locked -p rnix-cli";
                dontUseCmakeConfigure = true;
                env = commonEnv;
                preBuild = protoSetup;
                preCheck = protoSetup;
              };
            };
          };
        }
        // lib.optionalAttrs (enablePgo || enableBolt) {
          buildPhaseCargoCommand = ''
            ${trainingScript}
            rel_sub="''${CARGO_BUILD_TARGET:+''${CARGO_BUILD_TARGET}/}release"

            ${lib.optionalString enablePgo ''
              echo "=== Stage 1: PGO profile generation (${targetCpu}) ==="
              rm -rf "$TMPDIR/pgo-prof" "$TMPDIR/pgo.profdata"
              mkdir -p "$TMPDIR/pgo-prof"
              LLVM_PROFILE_FILE="$TMPDIR/pgo-prof/default_%m_%p.profraw" \
                CARGO_BUILD_RUSTFLAGS="${baseRustflags} -C profile-generate=$TMPDIR/pgo-prof" \
                CARGO_PROFILE_RELEASE_LTO="thin" \
                CARGO_PROFILE_RELEASE_CODEGEN_UNITS="16" \
                cargo build --release --offline --locked -p rnix-cli --target-dir target-pgo-gen

              pgo_bin="target-pgo-gen/$rel_sub/rnix"
              test -x "$pgo_bin"
              LLVM_PROFILE_FILE="$TMPDIR/pgo-prof/default_%m_%p.profraw" \
                run_rnix_training "$pgo_bin" pgo

              ${llvmPackages_23.llvm}/bin/llvm-profdata merge \
                -o "$TMPDIR/pgo.profdata" "$TMPDIR/pgo-prof"
              test -s "$TMPDIR/pgo.profdata"
            ''}

            echo "=== Stage 2: FatLTO (CGU=1)${lib.optionalString enablePgo " + PGO-use"}${lib.optionalString enableBolt " + ld.lld (--emit-relocs)"} ==="
            ${lib.optionalString enableBolt ''
              export PATH="${llvmPackages_23.lld}/bin:$PATH"
            ''}
            use_flags="${baseRustflags}${lib.optionalString enablePgo " -C profile-use=$TMPDIR/pgo.profdata"}${lib.optionalString enableBolt " -C link-arg=-fuse-ld=lld -C link-arg=-Wl,--emit-relocs -C link-arg=-Wl,-rpath,${runtimeLibPath}"}"
            ${lib.optionalString enableBolt ''NIX_CFLAGS_LINK="" \''}
            CARGO_BUILD_RUSTFLAGS="$use_flags" \
            CARGO_PROFILE_RELEASE_LTO="fat" \
            CARGO_PROFILE_RELEASE_CODEGEN_UNITS="1" \
            CARGO_PROFILE_RELEASE_STRIP="${if enableBolt then "none" else "symbols"}" \
              cargo build --release --offline --locked -p rnix-cli --target-dir target-pgo-use

            final_bin="target-pgo-use/$rel_sub/rnix"
            test -x "$final_bin"

            ${lib.optionalString enableBolt ''
              echo "=== Stage 3: LLVM BOLT instrumentation + layout optimization ==="
              ${llvmPackages_23.llvm}/bin/llvm-readelf -S "$final_bin" | grep -q "\.rela\.text"
              rm -f "$TMPDIR"/rnix.fdata* "$TMPDIR/rnix.merged.fdata" "$TMPDIR/rnix.bolt-inst" "$TMPDIR/rnix.bolted"

              ${llvmPackages_23.bolt}/bin/llvm-bolt "$final_bin" \
                -o "$TMPDIR/rnix.bolt-inst" \
                --instrument \
                --instrumentation-file="$TMPDIR/rnix.fdata" \
                --instrumentation-file-append-pid
              test -x "$TMPDIR/rnix.bolt-inst"

              run_rnix_training "$TMPDIR/rnix.bolt-inst" bolt

              ${llvmPackages_23.bolt}/bin/merge-fdata "$TMPDIR"/rnix.fdata* > "$TMPDIR/rnix.merged.fdata"
              test -s "$TMPDIR/rnix.merged.fdata"

              ${llvmPackages_23.bolt}/bin/llvm-bolt "$final_bin" \
                -o "$TMPDIR/rnix.bolted" \
                --data="$TMPDIR/rnix.merged.fdata" \
                --bolt-info=false \
                --reorder-blocks=ext-tsp \
                --reorder-functions=cdsort \
                --split-functions \
                --split-all-cold \
                --icf=all \
                --dyno-stats
              test -x "$TMPDIR/rnix.bolted"

              "$TMPDIR/rnix.bolted" --version | grep -q "2.28.0-rnix"
              test "$("$TMPDIR/rnix.bolted" eval --offline --expr '1 + 2')" = "3"
              ${llvmPackages_23.llvm}/bin/llvm-strip --strip-unneeded "$TMPDIR/rnix.bolted"
              cp "$TMPDIR/rnix.bolted" "$final_bin"
            ''}
          '';
          installPhaseCommand = ''
            rel_sub="''${CARGO_BUILD_TARGET:+''${CARGO_BUILD_TARGET}/}release"
            install -Dm755 "target-pgo-use/$rel_sub/rnix" "$out/bin/rnix"
          '';
        }
      )
    else
      rustPlatform.buildRustPackage {
        pname = "rnix-unwrapped";
        inherit
          version
          src
          nativeBuildInputs
          buildInputs
          ;
        cargoLock = {
          inherit lockFile;
        };
        cargoBuildFlags = [
          "-p"
          "rnix-cli"
        ];
        cargoTestFlags = [
          "-p"
          "rnix-cli"
        ];
        dontUseCmakeConfigure = true;
        doCheck = false;
        doInstallCheck = false;
        env = commonEnv;
        preBuild = protoSetup;
      };
in
stdenvNoCC.mkDerivation {
  pname = "rnix";
  inherit version;
  dontUnpack = true;
  dontConfigure = true;
  dontBuild = true;

  nativeBuildInputs = [ makeWrapper ];

  installPhase = ''
    runHook preInstall
    mkdir -p "$out/bin"
    makeWrapper "${unwrapped}/bin/rnix" "$out/bin/rnix" \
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
    runHook postInstall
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
    ja_err="$(LANG=ja_JP.UTF-8 LC_ALL= LC_MESSAGES= LANGUAGE= "$out/bin/nix" eval --expr '{ a = 1; }.b' 2>&1 || true)"
    printf '%s\n' "$ja_err" | grep -q "エラーコード: 1 \[E005\]"
    printf '%s\n' "$ja_err" | grep -q "改善方法:"
    en_err="$(LC_ALL=C "$out/bin/nix" eval --expr '{ a = 1; }.b' 2>&1 || true)"
    printf '%s\n' "$en_err" | grep -q "Error code: 1 \[E005\]"
    printf '%s\n' "$en_err" | grep -q "How to fix:"
    runHook postInstallCheck
  '';

  passthru = {
    inherit unwrapped;
    cargoDepsArtifacts = craneArtifacts;
    tests = unwrapped.tests or { };
  };

  meta = {
    description = "RNIX — Pure-Rust Nix & NixOS build system based on Snix";
    homepage = "https://github.com/hatake716/RNIX";
    license = lib.licenses.gpl3Only;
    platforms = lib.platforms.linux;
    mainProgram = "rnix";
    priority = 4;
  };
}
