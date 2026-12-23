{ lib, rustPlatform }:

rustPlatform.buildRustPackage {
  pname = "strata-tokenizer";
  version = "0.1.0";
  src = lib.cleanSourceWith {
    src = ../apps/strata-tokenizer-rs;
    filter = path: type: builtins.baseNameOf path != "target" && lib.cleanSourceFilter path type;
  };
  cargoLock.lockFile = ../apps/strata-tokenizer-rs/Cargo.lock;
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
