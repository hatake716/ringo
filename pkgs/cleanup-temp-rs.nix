# 一時データの並列集計と一括削除 (cleanup-temp の Rust 版: apps/cleanup-temp-rs)。
{
  lib,
  rustPlatform,
  pkg-config,
  sqlite,
  git,
  ...
}:

rustPlatform.buildRustPackage {
  pname = "cleanup-temp-rs";
  version = "1.0.0";
  src = lib.cleanSourceWith {
    src = ../apps/cleanup-temp-rs;
    filter = path: type:
      let
        base = builtins.baseNameOf path;
      in
      base != "target" && lib.cleanSourceFilter path type;
  };

  cargoLock = {
    lockFile = ../apps/cleanup-temp-rs/Cargo.lock;
  };

  nativeBuildInputs = [
    pkg-config
  ];

  buildInputs = [
    sqlite
  ];

  nativeCheckInputs = [
    git
  ];

  env.CARGO_BUILD_RUSTFLAGS = "-C debuginfo=0";

  doCheck = true;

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
