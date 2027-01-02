# Ringo OS 対話型ターミナルインストーラー (apps/ringo-installer-rs)。
{
  lib,
  fastCrane,
  ...
}:

let
  srcDir = ../apps/ringo-installer-rs;
in
fastCrane.mkFastPackage {
  pname = "ringo-installer-rs";
  version = "1.5.10";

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

  cargoLock = ../apps/ringo-installer-rs/Cargo.lock;

  env = {
    RINGO_EMBLEM_GRID_PATH = "${../desktop/ringo/shell/ringo-common/assets/ringo-emblem-grid.txt}";
  };

  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    test -x "$out/bin/ringo-installer"
    "$out/bin/ringo-installer" --help | grep -q -- --check-cpu
    "$out/bin/ringo-installer" --version | grep -q "1.5.10"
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
