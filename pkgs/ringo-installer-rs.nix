# Ringo OS 対話型ターミナルインストーラー (apps/ringo-installer-rs)。
{
  lib,
  rustPlatform,
  ...
}:

rustPlatform.buildRustPackage {
  pname = "ringo-installer-rs";
  version = "1.3.3";

  src = lib.cleanSourceWith {
    src = ../apps/ringo-installer-rs;
    filter = path: type:
      let
        base = builtins.baseNameOf path;
      in
      base != "target" && lib.cleanSourceFilter path type;
  };

  cargoLock = {
    lockFile = ../apps/ringo-installer-rs/Cargo.lock;
  };

  env = {
    CARGO_BUILD_RUSTFLAGS = "-C debuginfo=0";
    RINGO_EMBLEM_GRID_PATH = "${../desktop/ringo/shell/ringo-common/assets/ringo-emblem-grid.txt}";
  };

  doCheck = true;

  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    test -x "$out/bin/ringo-installer"
    "$out/bin/ringo-installer" --help | grep -q -- --check-cpu
    "$out/bin/ringo-installer" --version | grep -q "1.3.3"
    "$out/bin/ringo-installer" --preview-banner | grep -q "Ringo OS Installer"
    runHook postInstallCheck
  '';

  meta = {
    description = "Interactive terminal installer for Ringo OS";
    license = lib.licenses.mit;
    platforms = lib.platforms.linux;
    mainProgram = "ringo-installer";
  };
}
