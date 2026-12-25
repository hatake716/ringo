# 一時データの並列集計と一括削除 (cleanup-temp の Rust 版: apps/cleanup-temp-rs)。
{
  lib,
  fastCrane,
  pkg-config,
  sqlite,
  git,
  ...
}:

let
  srcDir = ../apps/cleanup-temp-rs;
in
fastCrane.mkFastPackage {
  pname = "cleanup-temp-rs";
  version = "1.0.0";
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

  cargoLock = ../apps/cleanup-temp-rs/Cargo.lock;

  nativeBuildInputs = [
    pkg-config
  ];

  buildInputs = [
    sqlite
  ];

  nativeCheckInputs = [
    git
  ];

  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    test -x "$out/bin/cleanup-temp"
    "$out/bin/cleanup-temp" --help > /dev/null
    "$out/bin/cleanup-temp" --list | grep -q nix-garbage
    runHook postInstallCheck
  '';

  meta = {
    description = "Report and clean unused temporary data in parallel (Rust)";
    license = lib.licenses.mit;
    platforms = lib.platforms.linux;
    mainProgram = "cleanup-temp";
  };
}
