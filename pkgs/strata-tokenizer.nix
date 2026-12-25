{ lib, fastCrane }:

let
  srcDir = ../apps/strata-tokenizer-rs;
in
fastCrane.mkFastPackage {
  pname = "strata-tokenizer";
  version = "0.1.0";
  depsSrc = lib.cleanSourceWith {
    src = srcDir;
    name = "source";
    filter = path: type: builtins.baseNameOf path != "target" && lib.cleanSourceFilter path type;
  };
  src = lib.fileset.toSource {
    root = srcDir;
    fileset = lib.fileset.difference srcDir (lib.fileset.maybeMissing (srcDir + "/target"));
  };
  cargoLock = ../apps/strata-tokenizer-rs/Cargo.lock;
  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    test -f "$out/lib/libstrata_tokenizer.so"
    runHook postInstallCheck
  '';
  meta = {
    description = "Native tokenizer for Strata's Qwen3.8 Flash Next and Qwen4 models";
    platforms = [ "x86_64-linux" ];
  };
}
