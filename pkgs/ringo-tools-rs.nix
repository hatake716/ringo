# Category 3 デスクトップランタイム・ビルド補助ツール群の Nix パッケージ (desktop/ringo/shell/ringo-tools-rs)。
# ringo-appearance-apply、ringo-normalize-app-icons、
# ringo-build-tool、ringo-apply-helper、ringo-verify、ringo-tuigreet-theme-sync を提供する。
{
  lib,
  fastCrane,
  dconf,
  ...
}:

let
  depsSrc = lib.cleanSourceWith {
    src = ../desktop/ringo/shell;
    name = "source";
    filter = path: type:
      let
        base = builtins.baseNameOf path;
        rel = lib.removePrefix (toString ../desktop/ringo/shell + "/") (toString path);
      in
      base != "target"
      && lib.cleanSourceFilter path type
      && (
        rel == "ringo-tools-rs"
        || lib.hasPrefix "ringo-tools-rs/" rel
        || rel == "ringo-common"
        || lib.hasPrefix "ringo-common/" rel
      );
  };
in
fastCrane.mkFastPackage {
  pname = "ringo-tools-rs";
  version = "0.2.0";
  inherit depsSrc;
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

  cargoLock = ../desktop/ringo/shell/ringo-tools-rs/Cargo.lock;

  nativeBuildInputs = [
    dconf
  ];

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
