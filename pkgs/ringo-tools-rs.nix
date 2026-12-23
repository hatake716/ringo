# Category 3 デスクトップランタイム・ビルド補助ツール群の Nix パッケージ (desktop/ringo/shell/ringo-tools-rs)。
# ringo-appearance-apply、ringo-normalize-app-icons、
# ringo-build-tool、ringo-apply-helper、ringo-verify、ringo-tuigreet-theme-sync を提供する。
{
  lib,
  rustPlatform,
  dconf,
  ...
}:

rustPlatform.buildRustPackage {
  pname = "ringo-tools-rs";
  version = "0.2.0";
  src = lib.fileset.toSource {
    root = ../desktop/ringo/shell;
    fileset = lib.fileset.difference
      (lib.fileset.unions [
        ../desktop/ringo/shell/ringo-tools-rs
        ../desktop/ringo/shell/ringo-common
      ])
      (lib.fileset.unions [
        (lib.fileset.maybeMissing ../desktop/ringo/shell/ringo-tools-rs/target)
        (lib.fileset.maybeMissing ../desktop/ringo/shell/ringo-common/target)
      ]);
  };
  sourceRoot = "source/ringo-tools-rs";

  cargoLock = {
    lockFile = ../desktop/ringo/shell/ringo-tools-rs/Cargo.lock;
  };

  nativeBuildInputs = [
    dconf
  ];

  env.CARGO_BUILD_RUSTFLAGS = "-C debuginfo=0";

  doCheck = true;

  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    for bin in ringo-appearance-apply ringo-normalize-app-icons ringo-build-tool ringo-apply-helper ringo-verify ringo-tuigreet-theme-sync; do
      test -x "$out/bin/$bin"
      "$out/bin/$bin" --help > /dev/null
    done
    runHook postInstallCheck
  '';

  meta = {
    description = "Rust desktop runtime and Pulsar build tools (appearance sync, tuigreet theme sync, app icon normalization, metadata/schema helpers)";
    license = lib.licenses.mit;
    platforms = lib.platforms.linux;
  };
}
